use anyhow::{anyhow, bail, Context, Result};
use rand::RngCore;
use std::net::ToSocketAddrs;
use tracing::{info, warn};

use crate::airplay::ap2::DigestChallenge;
use crate::airplay::control::{Control, Response};
use crate::airplay::fairplay;
use crate::airplay::hap_verify::{HapVerify, CONTROL_READ_INFO, CONTROL_SALT, CONTROL_WRITE_INFO};
use crate::airplay::kdf::derive_key;
use crate::airplay::pair_setup::{Credentials, PairSetup, TRANSIENT_PIN};
use crate::airplay::pairing::{self, PairVerify};
use crate::airplay::plist::Plist;
use crate::airplay::tlv::{self, Tlv8};
use crate::airplay::{AIRPLAY_USER_AGENT, NEEDS_PAIRING};

const EKEY_LENGTH: usize = 72;
const KEY_MESSAGE_LENGTH: usize = 164;

/// How a session's `ekey` names the media key.
///
/// The default is what this sender has always sent: 72 bytes of noise, whose
/// FairPlay unwrap on both sides yields the key. The other two spellings carry
/// the key *in* the blob — the 256-byte RSA block a receiver written against the
/// AirPlay 1 audio line reads, in either of the two paddings that line uses. They
/// are one variable each, and they are rungs rather than defaults: a receiver
/// answers `200` to a `SETUP` whatever the `ekey` holds, so the only way to tell
/// which spelling a given box reads is to send it and look at the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EkeySpelling {
    /// Random bytes; the key is derived from them by both sides.
    Fairplay,
    /// The AES key wrapped with OAEP-SHA1, which is what the RAOP audio
    /// description does and what this receiver already unwraps.
    RsaOaep,
    /// The AES key wrapped with PKCS#1 v1.5, which is the padding the mirror
    /// line's receivers are written against.
    RsaPkcs1,
}

impl EkeySpelling {
    pub fn label(self) -> &'static str {
        match self {
            EkeySpelling::Fairplay => "fairplay",
            EkeySpelling::RsaOaep => "rsa-oaep",
            EkeySpelling::RsaPkcs1 => "rsa-pkcs1",
        }
    }

    /// Whether the session key is inside the `ekey` rather than derived from it.
    pub fn wrapped(self) -> bool {
        !matches!(self, EkeySpelling::Fairplay)
    }
}

/// The spelling a name selects, or `None` for a name that selects none.
///
/// Split out because this crate's tests do not touch the process environment,
/// and a pin that cannot be read by a test can only be read by a cell.
fn spelling_of(name: &str) -> Option<EkeySpelling> {
    match name.trim().to_ascii_lowercase().as_str() {
        "" | "fairplay" => Some(EkeySpelling::Fairplay),
        "rsa" | "oaep" | "rsa-oaep" => Some(EkeySpelling::RsaOaep),
        "pkcs1" | "rsa-pkcs1" => Some(EkeySpelling::RsaPkcs1),
        _ => None,
    }
}

/// The spelling `AEROSEND_AP1_EKEY` asks for, if it asks for one.
///
/// A name that matches no spelling warns and falls back rather than picking one:
/// a cell whose log does not say which `ekey` went out cannot be read as either.
fn ekey_spelling() -> EkeySpelling {
    spelling_from(std::env::var("AEROSEND_AP1_EKEY").ok())
}

/// The same reading, with the environment value handed in.
///
/// The default branch is the compat guarantee — no variable means the FairPlay
/// blob exactly as before — and a branch that only reads the live process
/// environment is a branch no test can observe.
fn spelling_from(value: Option<String>) -> EkeySpelling {
    let Some(name) = value else {
        return EkeySpelling::Fairplay;
    };
    let Some(spelling) = spelling_of(&name) else {
        warn!("AEROSEND_AP1_EKEY={name} names no ekey spelling; using the FairPlay default");
        return EkeySpelling::Fairplay;
    };
    warn!(
        "mirror `ekey` pinned to {} (AEROSEND_AP1_EKEY)",
        spelling.label()
    );
    spelling
}

/// The `ekey` value the SETUP carries: a whole RSA block holding the session key
/// when the spelling says to hand it over, and otherwise the 72 random bytes the
/// FairPlay line has always carried — where the blob describes how to rebuild a
/// key the receiver is expected to already have.
///
/// Split out because the two shapes are what a receiver's whole answer turns on,
/// and a builder only reachable through a live session is a builder no test can
/// hold.
fn ekey_blob(spelling: EkeySpelling, carried_key: Option<[u8; 16]>) -> Result<Vec<u8>> {
    let Some(key) = carried_key else {
        let mut blob = [0u8; EKEY_LENGTH];
        rand::thread_rng().fill_bytes(&mut blob);
        return Ok(blob.to_vec());
    };
    let identity = crate::receiver::airplay::crypto::RsaIdentity::raop()
        .context("the AirPlay RSA identity could not be loaded")?;
    let wrapped = match spelling {
        EkeySpelling::RsaPkcs1 => identity.wrap_aes_key_pkcs1(&key)?,
        _ => identity.wrap_aes_key(&key)?,
    };
    if wrapped.len() != 256 {
        bail!(
            "the `ekey` wrap is {} bytes; this is not the 2048-bit AirPlay key",
            wrapped.len()
        );
    }
    info!(
        "the `ekey` carries the session key, wrapped under the AirPlay RSA identity ({}); \
         asked for by AEROSEND_AP1_EKEY",
        spelling.label()
    );
    Ok(wrapped)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
}

pub struct MirrorSession {
    pub control: Control,
    pub data_port: u16,
    /// The picture's UDP endpoint, when the receiver negotiates media in a
    /// `Transport:` header instead of naming a TCP mirror port.
    ///
    /// A receiver in the RAOP line refuses the stream plist outright — measured
    /// on PigeonCast, whose `SETUP *` carrying `{"streams":[{type:110}]}` answers
    /// 400 — while the same body in a request that names a transport answers 200
    /// with a fresh `server_port`. Its `/info` advertises a 1920x1080 display, so
    /// the screen is wanted; it just arrives as datagrams rather than a byte
    /// stream. `None` is the conventional TCP connection at `data_port`.
    pub video_udp: Option<VideoUdp>,
    /// The receiver's `(control, data)` sockets for mirrored audio, when the
    /// session asked for stream 96 and the receiver answered it.
    pub audio_ports: Option<(u16, u16)>,
    /// The second half of a `client_port=A-B` promise made on the datagram form
    /// of the audio SETUP, held open for the life of the session. The plist form
    /// names one port only, so it leaves this empty.
    pub audio_rtcp: Option<std::net::UdpSocket>,
    /// AirPlay 2: the screen-audio stream the session negotiated, with the
    /// sockets it advertised. The AirPlay 1 path leaves this empty and pumps
    /// `audio_ports` with the FairPlay key instead — the two dialects put
    /// different payloads behind the same stream number.
    pub audio: Option<crate::airplay::ap2::AudioStream>,
    pub connection_id: u64,
    pub aes_key: [u8; 16],
    /// Whether the picture on the mirror socket is enciphered.
    ///
    /// The AirPlay 1 key comes from the hardcoded factory SAP plus the key
    /// message this sender puts in its own `fp-setup` request, so it is only a
    /// shared key when the receiver derives it the same way — which its answer to
    /// the select says: the factory SAP's certificate is a constant, anything
    /// else is a receiver that is not in the exchange. Such a receiver gets an
    /// unencrypted session, because frames sealed under a key it cannot compute
    /// are noise on its screen.
    /// `AEROSEND_AP1_CLEAR=1` forces the same choice for one session.
    pub encrypt_video: bool,
    /// AirPlay 2: the DataStream key the mirror socket is sealed with. `None`
    /// means the session uses the AirPlay 1 AES-CTR path.
    pub video_key: Option<[u8; 32]>,
    /// AirPlay 2: the clock identity every frame header names as its timeline —
    /// our own grandmaster id when the timing ports were ours, the receiver's
    /// when they were not. Unused on the AirPlay 1 path.
    pub timeline_id: u64,
    /// AirPlay 2: the presentation clock the timing packets and the frame stamps
    /// share, so a picture is scheduled on the instant the receiver was told.
    pub media: std::sync::Arc<crate::airplay::ptp::MediaClock>,
    /// AirPlay 2: the gPTP grandmaster, kept running by the session. Dropping it
    /// stops the timing packets the receiver is locked to.
    pub ptp: Option<crate::airplay::ptp::PtpMaster>,
    /// AirPlay 2: the NTP timing port the SETUP advertised, kept answering by the
    /// session. Dropping it leaves the receiver's queries unanswered.
    pub ntp: Option<crate::airplay::ntp::NtpTiming>,
    /// The AirPlay 2 event channel, kept open by the session.
    pub event: Option<std::net::TcpStream>,
    /// AirPlay 2: the URI and `Session` value every request of this session
    /// carries, so `TEARDOWN` names the session it is ending. A receiver that is
    /// not told which session to drop keeps the previous screen up — and a
    /// receiver still holding a screen refuses to start the next one.
    pub ap2_session: Option<Ap2Session>,
    /// The IV sent in the first SETUP. The video keystream uses it as a CTR
    /// counter; every mirrored audio packet starts CBC from it again.
    pub eiv: [u8; 16],
    /// The ECDH secret the mirroring key is hashed with. A session that ran no
    /// pairing has none to hand over, and 当贝投屏I7 was measured wanting the
    /// buffer zero-filled rather than absent: it refuses a cleartext SETUP, and
    /// the frames sealed under `SHA-512(aesKey ‖ 32 zeros)` mirrored normally on
    /// screen at 22:26. So an unauthenticated session sends thirty-two `0`s —
    /// the same shape a receiver that skipped the exchange would compute — and
    /// `AEROSEND_AP1_NO_ECDH_HASH=1` is how the other shape is tested.
    pub shared_secret: [u8; 32],
    pub display: Option<Display>,
    pub name: String,
}

/// A receiver's UDP media endpoint, with the sockets this sender named for it in
/// the `Transport:` header.
///
/// The client ports have to be ports that exist: the transport is the receiver's
/// instructions for where replies go, and a sender that makes the numbers up
/// leaves anything it sends with nowhere to arrive. The second socket is the pair
/// the transport's `client_port=A-B` promises and is held open for that reason,
/// even though the picture itself only ever leaves from the first.
pub struct VideoUdp {
    /// The socket the picture leaves from — the transport's first client port.
    pub data: std::net::UdpSocket,
    /// The transport's second client port, kept bound.
    pub rtcp: std::net::UdpSocket,
    /// The receiver's own socket, from the answer's `server_port`.
    pub peer: std::net::SocketAddr,
}

/// The two identifiers an AirPlay 2 session is addressed by, with the password
/// credentials it was authenticated with.
pub struct Ap2Session {
    /// The `rtsp://receiver:port/<stream id>` every request of the session names.
    pub uri: String,
    /// The `sessionUUID` handed to the receiver in the control SETUP, and the
    /// value of the `Session` header on every request after it.
    pub id: String,
    /// The challenge the receiver put in front of the session requests, when it
    /// put one there at all.
    pub digest: Option<DigestChallenge>,
    /// The password the pairing stored for this receiver, if it had one.
    pub password: Option<String>,
}

/// Compression type announced for mirrored audio. 4 is AAC-LC, which ffmpeg's
/// stock build can encode; Apple's own senders announce 8 (AAC-ELD), and that
/// encoder needs libfdk_aac.
pub const MIRROR_AUDIO_COMPRESSION_TYPE: i64 = 4;
/// One AAC-LC access unit; the RTP clock advances by this much per packet.
pub const MIRROR_AUDIO_SAMPLES_PER_PACKET: i64 = 1024;

impl MirrorSession {
    /// `audio_control_port` is the sender's own UDP port for stream 96, where
    /// the receiver sends retransmission requests. Passing `None` skips the
    /// stream entirely, so a receiver with audio switched off allocates nothing.
    /// On the AirPlay 2 path the port itself is not used — that session binds
    /// its own pair and hands them back — but its presence is still what asks
    /// for the stream.
    pub fn open(host: &str, port: u16, audio_control_port: Option<u16>) -> Result<Self> {
        Self::open_with(host, port, audio_control_port, false, None)
    }

    /// The same, but signing with a stored pairing when the receiver has one.
    ///
    /// A receiver that asks for a code only accepts the HAP exchange; a receiver
    /// that does not would reject it, so the choice comes from whether this
    /// machine paired with that device, not from guessing at the advert.
    ///
    /// `audio_carried` says whether the caller really has an audio stream to put
    /// on the wire. It matters because the *request* for stream 96 and the
    /// *claim* that this session carries audio are two different questions, and
    /// 乐播 8.4.32 answers them differently: a session that never asked for the
    /// audio stream is cut at ~15 s (4 of 4), while one that asked — and was
    /// refused `604` — held to our own `TEARDOWN` (2 of 2), so the question is
    /// what it waits for, not whether the answer was yes.
    pub fn open_with(
        host: &str,
        port: u16,
        audio_control_port: Option<u16>,
        audio_carried: bool,
        auth: Option<&Credentials>,
    ) -> Result<Self> {
        let mut control = Control::connect(host, port)?;
        let advert = read_advert(&mut control)?;
        // The authentication dialect decides how the receiver spells SETUP:
        // Apple's own sessions use the AirPlay 2 HTTP form, while the legacy
        // exchange is what third-party receivers implement — and several of
        // them answer 501 to the HTTP SETUP and only take the RTSP method.
        // The authentication dialect also decides the FairPlay handshake: an
        // AirPlay 2 session (HAP or transient) uses FairPlay SAP, while the
        // legacy exchange is what AirPlay 1 receivers implement.
        // `keyless` is the fourth question the dialect answers: whether this
        // session was opened by any exchange that could produce a key at all.
        // `reconnect` is the fifth: whether the pairing attempt was abandoned
        // mid-exchange, leaving a receiver that will not answer this socket.
        let (
            shared_secret,
            control_write,
            control_read,
            mut spelling,
            fairplay_sap,
            keyless,
            reconnect,
            hap_verified,
        ) = match auth {
            Some(credentials) => {
                let shared = run_hap_pair_verify(&mut control, credentials)?;
                (
                    shared,
                    derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &shared),
                    derive_key(CONTROL_SALT, CONTROL_READ_INFO, &shared),
                    SetupSpelling::Http,
                    true,
                    false,
                    false,
                    // The stored-credential line encrypts its own control channel
                    // inside the exchange; this flag is for the line that does not.
                    false,
                )
            }
            None => {
                let identity = read_identity(&mut control, &advert)?;
                let mut verify = PairVerify::start();
                match run_pair_verify(
                    &mut control,
                    &mut verify,
                    &identity,
                    advert.public_key.is_some(),
                )? {
                    VerifyOutcome::Verified => {
                        let shared = verify
                            .shared_secret()
                            .context("pair-verify finished without a shared secret")?;
                        info!(
                            "pair-verify verified against the key the receiver advertised: this \
                             receiver runs a real pairing stack"
                        );
                        (
                            shared,
                            derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &shared),
                            derive_key(CONTROL_SALT, CONTROL_READ_INFO, &shared),
                            SetupSpelling::Rtsp,
                            false,
                            false,
                            false,
                            true,
                        )
                    }
                    // The exchange is complete on both sides, so this is the
                    // connection the session must continue on: the receiver's
                    // gate is the completion, not the key. The X25519 secret is
                    // real even though the signature is not — it is computed
                    // against the key the receiver advertised — so a receiver
                    // that runs the exchange for its DataStream keys holds the
                    // same one. `AEROSEND_AP2_TRUST_UNVERIFIED=1` asks for that
                    // dialect first; otherwise the session takes the AirPlay 1
                    // cipher and the legacy SETUP framing the receiver just
                    // took part in.
                    VerifyOutcome::Unverified => {
                        let shared = verify
                            .shared_secret()
                            .context("pair-verify finished without a shared secret")?;
                        if std::env::var_os("AEROSEND_AP2_TRUST_UNVERIFIED").is_some() {
                            info!(
                                "pair-verify completed without a verified signature; taking the \
                                 AirPlay 2 dialect on the exchange's secret, forced by \
                                 AEROSEND_AP2_TRUST_UNVERIFIED"
                            );
                            (
                                shared,
                                derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &shared),
                                derive_key(CONTROL_SALT, CONTROL_READ_INFO, &shared),
                                SetupSpelling::Http,
                                true,
                                false,
                                false,
                                false,
                            )
                        } else {
                            // The X25519 secret this exchange produced is real —
                            // only the signature over it failed to verify — so a
                            // session that means to seal its media with it keeps
                            // it. `AEROSEND_MEDIA_AP2=1` is that session; the
                            // default throws the secret away and mirrors in the
                            // clear, which is what a receiver running no HAP at
                            // all expects.
                            let keep = std::env::var_os("AEROSEND_MEDIA_AP2").is_some();
                            info!(
                                "pair-verify completed without a verified signature; continuing \
                                 on the same connection with the legacy session{}",
                                if keep {
                                    " and the exchange's secret held for the media seal"
                                } else {
                                    " with no key"
                                }
                            );
                            (
                                if keep { shared } else { [0u8; 32] },
                                [0u8; 32],
                                [0u8; 32],
                                SetupSpelling::Rtsp,
                                false,
                                !keep,
                                false,
                                false,
                            )
                        }
                    }
                    VerifyOutcome::Unsupported => {
                        if let Some((write_key, read_key)) =
                            run_transient_pair_setup(&mut control)?
                        {
                            // Code-free receiver: the transient exchange is the
                            // one modern ones implement.
                            (
                                write_key,
                                write_key,
                                read_key,
                                SetupSpelling::Http,
                                true,
                                false,
                                false,
                                false,
                            )
                        } else {
                            // The receiver runs no exchange this sender knows: not
                            // the legacy verify, not transient pairing. That is what
                            // an AirPlay 1 module answers — it authenticates nothing
                            // and starts its session with FairPlay and a SETUP,
                            // which is the exchange below. Its control channel stays
                            // in the clear and the SETUP framing is whichever one
                            // the receiver does not refuse.
                            info!(
                                "the receiver runs no pairing exchange; opening an \
                                 unauthenticated AirPlay 1 session"
                            );
                            // The receiver still hashes its mirroring key with a
                            // 32-byte buffer; with no exchange to fill it, that
                            // buffer is zeros on the one device this shape was
                            // measured on (22:26, picture confirmed on screen), so
                            // that is what goes up. `AEROSEND_AP1_NO_ECDH_HASH=1`
                            // is the other shape, kept A/B-able because a second
                            // receiver may not zero it the same way.
                            if std::env::var_os("AEROSEND_AP1_NO_ECDH_HASH").is_some() {
                                info!(
                                    "not hashing the mirror key with a zeroed secret, forced by \
                                     AEROSEND_AP1_NO_ECDH_HASH"
                                );
                            }
                            (
                                [0u8; 32],
                                [0u8; 32],
                                [0u8; 32],
                                SetupSpelling::Undecided,
                                false,
                                true,
                                true,
                                false,
                            )
                        }
                    }
                }
            }
        };
        // A pairing exchange this session walked away from — a body with no
        // challenge in it — can leave the receiver waiting on a half-finished
        // exchange, and some answer the next request by closing the socket.
        // Measured on 乐播: after an abandoned pair-verify, the SETUP on that
        // same connection was never answered at all. A session with no pairing
        // on it should not inherit anything from the attempts, so it starts on
        // a fresh connection — except when the exchange was completed, where
        // this connection *is* the session.
        if reconnect {
            control = Control::connect(host, port)?;
        }
        // A receiver that signs pair-verify with the key it published runs a real
        // pairing stack, and a real stack encrypts the control channel with the
        // exchange's keys once the exchange is done — every request after M4 rides
        // that cipher, including the ones that bind the stream. The newest 乐播
        // answers a cleartext SETUP on such a connection with `603 Handshake Auth
        // Error` after a *verified* exchange, which is the literal statement of
        // "I do not consider this request authenticated". `AEROSEND_AP1_ENCRYPT_
        // CONTROL=1` switches the connection to the pairing keys before anything
        // is announced or bound, so the question is asked on one variable: the
        // answer is a status code, and no screen is needed to read it.
        if hap_verified && std::env::var_os("AEROSEND_AP1_ENCRYPT_CONTROL").is_some() {
            control
                .enable_encryption(control_write, control_read)
                .context("the control channel could not be switched to the pairing keys")?;
            info!(
                "the control channel is encrypted with the pair-verify keys, asked for by \
                 AEROSEND_AP1_ENCRYPT_CONTROL"
            );
        }
        let (key_message, factory_sap, select_answered) = run_fp_setup(&mut control, fairplay_sap)?;

        if fairplay_sap {
            // AirPlay 2: the receiver opens the session only after FairPlay SAP
            // and, when it has a password, only to a request that already
            // carries Digest credentials. The challenge has to come from a
            // probe on a separate connection: a 401 on this one makes the
            // receiver stop answering.
            let password = auth.and_then(|credentials| credentials.password.clone());
            let digest = match (&password, auth) {
                (Some(password), Some(credentials)) => {
                    match find_digest_challenge(host, port, credentials, password) {
                        Ok(challenge) => challenge,
                        Err(error) => {
                            // Whether the gate exists is a question worth asking, not a
                            // condition worth failing a session over: a macOS receiver
                            // whose mirror service has not warmed up refuses or never
                            // answers this probe, and the session request that follows is
                            // the one that decides. Reporting the probe's socket timeout as
                            // the user's failure would hide that decision behind our own.
                            warn!(
                                "the digest probe did not reach the receiver: {error:#}; \
                                 opening the session without credentials"
                            );
                            None
                        }
                    }
                }
                _ => None,
            };
            let request = crate::airplay::ap2::Request {
                host,
                port,
                shared_secret: &shared_secret,
                digest,
                password: password.as_deref(),
                write_key: &control_write,
                read_key: &control_read,
                timing: crate::airplay::ap2::Timing::from_env(),
                audio: audio_carried,
            };
            let session = crate::airplay::ap2::negotiate(&mut control, &request)
                .with_context(|| format!("AirPlay 2 session with {host}:{port}"))?;
            info!(
                "Mirroring to {:?} on port {} (AirPlay 2)",
                advert.name, session.data_port
            );
            return Ok(MirrorSession {
                control,
                data_port: session.data_port,
                video_udp: None,
                audio_ports: None,
                audio_rtcp: None,
                audio: session.audio,
                connection_id: session.stream_id,
                aes_key: [0u8; 16],
                encrypt_video: true,
                video_key: Some(session.video_key),
                timeline_id: session.timeline_id,
                media: session.media,
                ptp: session.ptp,
                ntp: session.ntp,
                event: session.event,
                ap2_session: Some(Ap2Session {
                    uri: session.uri,
                    id: session.session_uuid,
                    digest: request.digest.clone(),
                    password: request.password.map(ToString::to_string),
                }),
                eiv: [0u8; 16],
                shared_secret,
                display: session.display.or(advert.display),
                name: advert.name,
            });
        }
        // A receiver that lists `ANNOUNCE` in its `OPTIONS` answer belongs to the
        // other AirPlay 1 generation: the one handed its media key in an SDP body
        // rather than through a FairPlay exchange. Measured on 乐播 — `Public:
        // ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, ...`, a `603 Handshake
        // Auth Error` for a key message of either FairPlay shape and a `604
        // Internal Audio Server Error` for the audio stream, which are RAOP
        // server codes, not AirPlay 2 ones. A receiver of that line that is never
        // announced a key holds none, so every picture written over it is noise —
        // which is the exact shape of "bytes swallowed at the offered bitrate, no
        // frame, forever".
        let connection_id = u64::from(rand::random::<u32>());
        // The SETUP target is part of the dialect, not decoration: Apple's own
        // senders address the session it is opening as `rtsp://host:port/<id>`,
        // and a receiver that reads an unknown target closes the connection
        // (measured on 乐播 with `*`). The wildcard is kept as a rung for the
        // receivers that only know it, but it is not the opening move.
        let session_uri = if std::env::var_os("AEROSEND_SETUP_STAR").is_some() {
            None
        } else {
            Some(format!("rtsp://{host}:{port}/{connection_id}"))
        };
        let uri = session_uri.as_deref();
        // The same session identity answers a second question: what a receiver
        // that keys its sessions by path treats as "described". A RAOP sender
        // announces the description to the URI it then binds and records, so a
        // receiver that looks the session up by that path reads an announcement
        // addressed `*` as a description of nothing — which is exactly the state
        // a `603` on the bind reports. `AEROSEND_AP1_ANNOUNCE_SESSION=1` asks the
        // question on its own: the same body, the same connection, and only the
        // target of ANNOUNCE and RECORD moves to the session's own URI.
        let session_target = if std::env::var_os("AEROSEND_AP1_ANNOUNCE_SESSION").is_some() {
            uri.unwrap_or("*")
        } else {
            "*"
        };
        let mut announced = if std::env::var_os("AEROSEND_AP1_ANNOUNCE").is_some() {
            announce_media_key(
                &mut control,
                &spelling,
                advert.display.as_ref(),
                session_target,
                "asked for by AEROSEND_AP1_ANNOUNCE",
            )
        } else {
            None
        };
        // A receiver only holds the key this session would send under if it
        // derives that key the same way: from the key message sent above and the
        // factory SAP. Its certificate answers that question before the session
        // starts, and "no key to share" has to mean a session carrying no key
        // material at all — plaintext frames behind a SETUP that still hands over
        // an `ekey` are noise to a receiver that then decrypts them.
        //
        // A wrapped `ekey` is not that claim: it hands the key over instead of
        // describing how to rebuild it, so the FairPlay verdict no longer decides
        // whether the session has a key at all.
        let ekey_spelling = ekey_spelling();
        let unencrypted = !ekey_spelling.wrapped()
            && announced.is_none()
            && ((std::env::var_os("AEROSEND_AP1_FORCE_KEY").is_none()
                && (!factory_sap || (keyless && !select_answered)))
                || std::env::var_os("AEROSEND_AP1_CLEAR").is_some());
        // A receiver whose server is the RAOP line keeps session state in the
        // order its methods arrive: `ANNOUNCE` describes the stream, `SETUP`
        // binds it, `RECORD` starts it. Measured on 乐播, the refusal of the key
        // material (`603 Handshake Auth Error`, in both shapes) came from a
        // session on which nothing had been announced — so it is not yet known
        // whether that answer is about the key or about a request that arrived
        // before the session existed. `AEROSEND_AP1_ANNOUNCED_KEYS=1` asks the
        // second question: announce the RSA-wrapped key, then still hand over the
        // FairPlay `ekey`. Its verdict is the status code, which needs no
        // screen — `200` means the refusal was about the missing announcement and
        // the FairPlay leg reopens; `603` again means the receiver refuses this
        // key material whatever precedes it.
        let announced_keys = std::env::var_os("AEROSEND_AP1_ANNOUNCED_KEYS").is_some();
        let eiv: [u8; 16] = announced
            .as_ref()
            .map(|a| a.iv)
            .unwrap_or_else(rand::random);
        // The key a wrapped `ekey` carries. Where the session also announced a
        // key it is the announced one, because a request holding two claims
        // about two different keys tells the receiver nothing about which to
        // believe.
        let carried_key: Option<[u8; 16]> = ekey_spelling.wrapped().then(|| {
            announced
                .as_ref()
                .map(|a| a.aes_key)
                .unwrap_or_else(rand::random)
        });
        let ekey: Vec<u8> = ekey_blob(ekey_spelling, carried_key)?;
        // A cleartext session has no key material to hand over, so the
        // keys-only SETUP would be ceremony — and it is ceremony some receivers
        // reject outright: measured on 乐播, a streams-less SETUP answers `500
        // Internal Server Error` with `Connection: close`, killing the socket
        // the completed pair-verify just opened. The mirror flags ride on the
        // stream SETUP instead, which an AirPlay 1 sender sends on its own
        // anyway (`trust` on that receiver: `200 OK` with a `dataPort`).
        //
        // A receiver that refuses the key SETUP is not thereby a receiver that
        // wants no key. The refusal is about a request that names no stream, and
        // the same material inside a request that does name one is a request such
        // a receiver can read — so a refusal here opens that rung instead of
        // ending the session, and only a receiver that refuses both shapes is a
        // receiver this sender has to picture in the clear.
        let mut encrypted = !unencrypted;
        let mut keys = if unencrypted || (announced.is_some() && !announced_keys) {
            // An announced key is already in the receiver's hands; a FairPlay key
            // message beside it would be a second, unreadable claim about which
            // key seals the stream.
            None
        } else if announced_keys || std::env::var_os("AEROSEND_AP1_KEY_IN_STREAM").is_some() {
            // A receiver that ends the connection over the dedicated key SETUP
            // never gets to answer the folded one — the socket is gone. This knob
            // asks for the folded shape first, so a session on such a receiver is
            // one request rather than a refusal and a dead socket.
            info!(
                "the key material rides on the stream SETUP, asked for by {}",
                if announced_keys {
                    "AEROSEND_AP1_ANNOUNCED_KEYS"
                } else {
                    "AEROSEND_AP1_KEY_IN_STREAM"
                }
            );
            Some((ekey.as_slice(), &eiv))
        } else {
            match setup_keys(&mut control, &mut spelling, uri, &ekey, &eiv) {
                Ok(()) => None,
                Err(error) => {
                    warn!(
                        "the key SETUP was refused ({error:#}); \
                         naming the key material in the stream SETUP instead"
                    );
                    Some((ekey.as_slice(), &eiv))
                }
            }
        };
        let mut video_udp = None;
        let mut data_port = 0;
        // Whether the stream has been described to a receiver that asked for the
        // description by refusing the bind. Once, because a receiver that refuses
        // again has given its answer.
        let mut described = false;
        // The shapes a video stream can be asked for, most preferred first: the
        // key material folded into the stream request, then the stream without
        // it, then the same stream over a UDP transport for the receiver that
        // reads no stream plist at all.
        //
        // The mirroring flags ride wherever the key material did, so the stream
        // request is the one shape already answered `200` with a `dataPort`
        // (measured on 乐播 with `isScreenMirroringSession` present and no key).
        // A session announced rather than keyed carries no key SETUP, so here
        // too the flags belong on the stream request.
        loop {
            match setup_video_stream(
                &mut control,
                &mut spelling,
                uri,
                connection_id,
                unencrypted || announced.is_some() || keys.is_some(),
                keys.as_ref().map(|(ekey, eiv)| (*ekey, *eiv)),
            ) {
                Ok(port) => {
                    data_port = port;
                    // The transport question is not settled by the plist being
                    // answered. A receiver in the RAOP line describes its media
                    // as `RTP/AVP` in the SDP it just accepted and binds a UDP
                    // port for that description, and a TCP `dataPort` it opens
                    // may belong to the other half of the same server. The
                    // ladder only asks for the datagram endpoint when the stream
                    // SETUP is refused outright, so on a receiver that answers
                    // `200` the datagram leg has never been offered at all —
                    // which is what this pin is for.
                    if std::env::var_os("AEROSEND_AP1_UDP_VIDEO").is_some() {
                        match setup_video_transport(&mut control, &mut spelling, uri) {
                            Ok(udp) => {
                                info!(
                                    "the pictures ride the datagram endpoint {} named by the \
                                     video SETUP, asked for by AEROSEND_AP1_UDP_VIDEO",
                                    udp.peer
                                );
                                video_udp = Some(udp);
                            }
                            Err(error) => warn!(
                                "the UDP video SETUP was refused ({error:#}); \
                                 the session keeps the TCP port it was given"
                            ),
                        }
                    }
                    break;
                }
                Err(error) => {
                    if keys.take().is_some() {
                        warn!(
                            "the key-bearing stream SETUP was refused ({error:#}); {}",
                            if announced.is_some() {
                                "the announcement the receiver answered 200 to is the only key \
                                 claim left, so the stream is sealed with that key"
                            } else {
                                "opening the session in the clear"
                            }
                        );
                        encrypted = false;
                        continue;
                    }
                    // The RAOP line keeps its session in the order the methods
                    // arrive: `ANNOUNCE` describes the stream, `SETUP` binds it,
                    // `RECORD` starts it. Measured on 乐播 (19:34, port 52244), a
                    // stream SETUP on a session where nothing was described is
                    // answered `603 Handshake Auth Error` even carrying no key at
                    // all, while the same request after an accepted announcement
                    // is answered `200` with a port — so the refusal can be about
                    // the missing description, and describing the stream is the
                    // rung that sits between that refusal and giving up.
                    //
                    // The same two cells on the newest 乐播 build (19:57 and
                    // 20:03, same port) both answer `603`: the announcement is
                    // accepted and the bind is still refused, on a connection
                    // whose pair-verify *verified* against the key the receiver
                    // published. `603` therefore has at least two readings, and
                    // the second — the session is not authenticated — is what the
                    // encrypted-control rung above asks about. The rung stays: a
                    // receiver that answers 603 only because nothing described its
                    // stream is won here, and a receiver that never answers 603
                    // never sees this leg.
                    if announced.is_none() && !described && refused_with(&error, 603) {
                        described = true;
                        if let Some(claim) = announce_media_key(
                            &mut control,
                            &spelling,
                            advert.display.as_ref(),
                            session_target,
                            "the bind was refused before anything described the stream, so this \
                             body is that description",
                        ) {
                            announced = Some(claim);
                            encrypted = false;
                            continue;
                        }
                    }
                    // A receiver in the RAOP line has no handler for a stream plist
                    // at all: measured on PigeonCast, which answers the request above
                    // with 400 and answers the same body the moment the request also
                    // names a transport with a port it has just bound. Its `/info`
                    // carries a display, so the screen is wanted — refusing it over
                    // the framing the receiver never implemented is a verdict it did
                    // not give.
                    warn!("the stream SETUP was refused ({error:#}); asking for the video the legacy way");
                    let udp = setup_video_transport(&mut control, &mut spelling, uri)
                        .context("the receiver took neither a stream SETUP nor a UDP transport")?;
                    video_udp = Some(udp);
                    // No TCP port belongs to this session; the writer is handed the
                    // datagram endpoint instead, and `mirror_addr` stays unused.
                    break;
                }
            }
        }
        let datagram_audio = std::env::var_os("AEROSEND_AP1_AUDIO_TRANSPORT").is_some();
        let mut audio_rtcp = None;
        let audio_ports = match audio_control_port {
            Some(local_port) => {
                if !audio_carried {
                    info!(
                        "asking for the mirrored audio stream although this session carries \
                         none: the question is on the wire, its answer is not expected \
                         (AEROSEND_AP1_ASK_AUDIO)"
                    );
                }
                // Two spellings of the same question. The datagram form is asked
                // first when pinned because the plist form's answer on the
                // receiver that needed this rung is already measured — a refusal
                // there is not new information, a refusal here is.
                let asked = if datagram_audio {
                    match setup_audio_transport(&mut control, &mut spelling, uri, local_port) {
                        Ok((ports, socket)) => {
                            info!(
                                "the audio stream rides datagrams, asked for by \
                                 AEROSEND_AP1_AUDIO_TRANSPORT: receiver ports {ports:?}"
                            );
                            audio_rtcp = Some(socket);
                            Ok(ports)
                        }
                        Err(error) => {
                            warn!("the UDP audio SETUP was refused ({error:#}); asking for stream 96 the plist way");
                            setup_audio_stream(&mut control, &mut spelling, uri, local_port)
                        }
                    }
                } else {
                    setup_audio_stream(&mut control, &mut spelling, uri, local_port)
                };
                match asked {
                    Ok(ports) => Some(ports),
                    Err(error) => {
                        // Video is the session; a receiver that will not take the
                        // audio stream should not cost the user the screen.
                        eprintln!("aerosend: mirrored audio was not negotiated: {error:#}");
                        None
                    }
                }
            }
            None => None,
        };
        start_recording(&mut control, &mut spelling, session_target)?;
        // An `ekey` the receiver refused is a claim it no longer holds, so on a
        // session that also announced a key the announcement is what the stream
        // gets sealed with — it is the one claim that was answered `200`, and a
        // session that fell to the clear after being handed a key it accepted
        // would measure nothing the announced rung had not already measured.
        let fairplay_claim = announced_keys && encrypted;
        let aes_key = if let Some(key) = carried_key {
            // The key the `ekey` was wrapped around: the receiver reads it out of
            // the blob, so this is the only key it can hold.
            key
        } else if announced.is_some() && !fairplay_claim {
            announced.as_ref().map(|a| a.aes_key).expect("the branch asks for it")
        } else if encrypted {
            // The key the receiver computes for itself from the same key message
            // and the `ekey` it was handed. On a session that also announced a
            // key this is the claim the pictures are sealed under, because it is
            // the claim the SETUP handed over last and the one this rung is
            // asking about.
            fairplay::decrypt_aes_key(&key_message, &ekey)
                .ok_or_else(|| anyhow!("the FairPlay unwrap produced no key"))?
        } else {
            [0u8; 16]
        };
        let encrypt_video = encrypted || announced.is_some();
        info!(
            "AirPlay 1 mirror cipher: {}",
            if carried_key.is_some() {
                "the AES key wrapped under the AirPlay RSA identity and carried in `ekey`, \
                 spelled with AEROSEND_AP1_EKEY: the pictures are sealed with the key the \
                 SETUP hands over rather than one both sides rebuild"
            } else if fairplay_claim {
                "the FairPlay key message and `ekey`, on a session whose key was ALSO announced \
                 in an SDP body, asked for by AEROSEND_AP1_ANNOUNCED_KEYS: the pictures are \
                 sealed with the key the SETUP hands over"
            } else if announced.is_some() && encrypt_video {
                "announced: the AES key wrapped under the AirPlay public key in an ANNOUNCE body, \
                 which is the key a receiver in the RAOP line can hold"
            } else if encrypt_video && factory_sap {
                "FairPlay 3 AES-CTR"
            } else if encrypt_video {
                "FairPlay 3 AES-CTR under the receiver's own SAP, forced by AEROSEND_AP1_FORCE_KEY"
            } else if !unencrypted {
                "cleartext: the receiver refused the key material in a SETUP of its own and in the stream SETUP"
            } else if !factory_sap {
                "cleartext: the receiver's answer to the FairPlay select is not the factory certificate, so it holds no shared key"
            } else if keyless && !select_answered {
                "cleartext: the receiver offered neither a pairing exchange nor a FairPlay certificate, \
                 so there is no key either side could rebuild"
            } else {
                "cleartext, forced by AEROSEND_AP1_CLEAR"
            }
        );
        if let Some(udp) = video_udp.as_ref() {
            info!(
                "AirPlay 1 video travels as datagrams to {} (client port {})",
                udp.peer,
                udp.data.local_addr().map(|a| a.port()).unwrap_or(0)
            );
        }
        // A receiver can answer the AirPlay 2 *stream* SETUP with a TCP data port
        // and refuse the AirPlay 2 *control* SETUP: measured on 乐播, stream 110
        // returned `200` with `dataPort` while the control SETUP returned `500
        // Internal Server Error` on the same connection. Its pair-verify still
        // completed, so both sides hold the same X25519 secret even though we
        // could not verify its signature — and a receiver in that shape reads its
        // media port and closes it a second later, which is what a DataStream
        // frame it cannot authenticate looks like from here.
        // `AEROSEND_MEDIA_AP2=1` seals this session's pictures with that secret
        // while every request keeps the legacy spelling the receiver took.
        let ap2_media = std::env::var_os("AEROSEND_MEDIA_AP2").is_some();
        let video_key = if ap2_media {
            if shared_secret == [0u8; 32] {
                warn!(
                    "asked for the AirPlay 2 media seal by env, but this session has no \
                     pair-verify secret to derive it from"
                );
                None
            } else {
                info!(
                    "media sealed as an AirPlay 2 DataStream on the pair-verify secret, forced by \
                     AEROSEND_MEDIA_AP2"
                );
                Some(crate::airplay::ap2::data_stream_key(
                    &shared_secret,
                    connection_id,
                ))
            }
        } else {
            None
        };
        // A seal alone is not an AirPlay 2 media stream: its frames are stamped
        // on the PTP timeline, and a receiver that schedules by that clock reads
        // an NTP stamp as a frame from forty years ago. Asking for the seal
        // therefore also asks for the clock — otherwise this cell measures a
        // session that no AirPlay 2 sender could have produced.
        let (ptp, media, timeline_id) = if video_key.is_some() {
            let media = std::sync::Arc::new(crate::airplay::ptp::MediaClock::new());
            let device_id = crate::airplay::ptp::random_device_id();
            let clock_id = crate::airplay::ptp::clock_id_from_device_id(&device_id);
            let master = crate::airplay::ap2::start_grandmaster(&control, host, clock_id, &media);
            let named = master.is_some();
            (
                master,
                media,
                if named { clock_id } else { 0 },
            )
        } else {
            (
                None,
                std::sync::Arc::new(crate::airplay::ptp::MediaClock::new()),
                0,
            )
        };
        if video_key.is_some() {
            info!(
                "the AirPlay 2 media seal {}",
                if timeline_id != 0 {
                    "rides a grandmaster this session is running"
                } else {
                    " has no grandmaster behind it, so frames carry the wall clock"
                }
            );
        }
        Ok(MirrorSession {
            control,
            data_port,
            video_udp,
            audio_ports,
            audio_rtcp,
            audio: None,
            connection_id,
            aes_key,
            encrypt_video,
            video_key,
            timeline_id,
            // The legacy path stamps with the caller's wall clock, so the
            // session has no presentation clock of its own.
            media,
            ptp,
            ntp: None,
            event: None,
            // The legacy exchange addresses its session by the receiver's own
            // `Session` id, which this path never collects; it ends the way it
            // always has.
            ap2_session: None,
            eiv: announced.as_ref().map(|claim| claim.iv).unwrap_or(eiv),
            shared_secret,
            display: advert.display,
            name: advert.name,
        })
    }

    pub fn mirror_addr(&self) -> String {
        format!("{}:{}", self.control.host(), self.data_port)
    }

    /// Ends the session on the receiver.
    ///
    /// An AirPlay 2 receiver holds the screen it was shown until the session
    /// address it handed out is retired: a `TEARDOWN` that names no session is a
    /// request to end nothing, and the next `SETUP` then waits behind a mirroring
    /// session that is already over. So the request carries the URI and the
    /// `sessionUUID` every other request of this session used.
    pub fn teardown(&mut self) {
        let mut headers = vec![("User-Agent", user_agent())];
        let uri = match &self.ap2_session {
            Some(session) => {
                headers.push(("Session", session.id.clone()));
                if let (Some(challenge), Some(password)) = (&session.digest, &session.password) {
                    headers.push((
                        "Authorization",
                        challenge.authorization("TEARDOWN", &session.uri, password),
                    ));
                }
                session.uri.clone()
            }
            None => "/".to_string(),
        };
        match self.control.rtsp("TEARDOWN", &uri, &headers, &[]) {
            Ok(response) => {
                info!("TEARDOWN {uri} answered {} {}", response.status, response.reason)
            }
            // The socket is the last thing this session owns; a receiver that did
            // not answer still loses it, which is what closes the mirror.
            Err(error) => warn!("TEARDOWN did not reach the receiver: {error:#}"),
        }
    }
}

fn user_agent() -> String {
    AIRPLAY_USER_AGENT.to_string()
}

fn octet_stream() -> String {
    "application/octet-stream".to_string()
}

fn binary_plist() -> String {
    "application/x-apple-binary-plist".to_string()
}

struct Advert {
    name: String,
    public_key: Option<[u8; 32]>,
    display: Option<Display>,
}

/// The headers a `GET /info` is asked with. The form of the question decides
/// whether some receivers answer it at all: `192.168.0.37:40479` (当贝投屏I7)
/// gave no bytes for `GET /info` carrying only a User-Agent, and answered 200
/// with an 836-byte plist — `displays` and `pk` included — the moment
/// `Accept: application/x-apple-binary-plist` was on the request. Apple's own
/// receivers answer either way, so the header costs nothing and covers both
/// shapes; without it the first request of the handshake reads as a receiver
/// that describes itself to nobody.
fn info_headers() -> [(&'static str, String); 2] {
    [("Accept", binary_plist()), ("User-Agent", user_agent())]
}

fn read_advert(control: &mut Control) -> Result<Advert> {
    let fallback = |why: String| {
        eprintln!("aerosend: {why}, continuing without an advert");
        Advert {
            name: "AirPlay receiver".to_string(),
            public_key: None,
            display: None,
        }
    };
    let mut response = match control.http("GET", "/info", &info_headers(), &[]) {
        Ok(response) => response,
        Err(error) => return Ok(fallback(format!("GET /info failed: {error}"))),
    };
    if response.status == 200 && response.body.is_empty() {
        response = ask_info_over_rtsp(control, response);
    }
    if response.status == 401 || response.status == 403 {
        // A receiver that will not even describe itself to this device is
        // asking for a pairing identity, not for another shape of request.
        bail!(
            "{NEEDS_PAIRING} 接收端要求先配对：它拒绝了未配对的访问。点“配对”，\
             输入接收端屏幕上显示的四位码即可。"
        );
    }
    if response.status != 200 {
        return Ok(fallback(format!("GET /info answered {}", response.status)));
    }
    let plist = response.plist("GET /info")?;
    let advertised = plist.get("pk");
    let public_key = advertised.and_then(Plist::as_data).and_then(read_key);
    // A receiver that publishes a `pk` the verifier cannot use is a different
    // fact from one that publishes nothing, and the difference decides where the
    // session's one candidate key comes from — which is the first thing a reader
    // needs to know when the signature below fails.
    if advertised.is_some() && public_key.is_none() {
        let shape = match advertised.and_then(Plist::as_data) {
            Some(bytes) => format!("{} bytes of data", bytes.len()),
            None => match advertised.and_then(Plist::as_str) {
                Some(text) => format!("the {} characters of text `{text}`", text.len()),
                None => "a field that is neither data nor text".to_string(),
            },
        };
        info!("the receiver's /info carries a `pk` that is not a 32-byte key: {shape}");
    }
    Ok(Advert {
        name: plist
            .get("name")
            .and_then(Plist::as_str)
            .unwrap_or("AirPlay receiver")
            .trim()
            .to_string(),
        public_key,
        display: read_display(&plist),
    })
}

/// Asking `/info` the way an RTSP-dialect receiver hears it.
///
/// PigeonCast (measured on `127.0.0.1:7000`, 2026-11-05) answers *every* HTTP
/// request with `200 OK, Content-Length: 0` — including `POST /pair-verify`,
/// which is how an empty 200 arrived here rather than as a refusal — while the
/// same question in RTSP framing returns its real 1210-byte advert, `displays`
/// and `features=0x4004a7fdfd5` and all. AirReceiver 3.1 is the same shape at
/// the SETUP step; this receiver is that dialect one request earlier. An empty
/// body with a success status is therefore not an answer about the receiver, it
/// is a question asked in the wrong framing, and the cost of asking twice is
/// one round trip on a receiver that would otherwise fail the session here.
fn ask_info_over_rtsp(control: &mut Control, http: Response) -> Response {
    match control.rtsp("GET", "/info", &[("User-Agent", user_agent())], &[]) {
        Ok(reply) if !reply.body.is_empty() => {
            info!("GET /info had no HTTP body; the receiver describes itself over RTSP framing");
            reply
        }
        Ok(_) => {
            info!("GET /info answered empty in both HTTP and RTSP framing");
            http
        }
        Err(error) => {
            info!(reason = %error, "GET /info over RTSP failed; keeping the HTTP reply");
            http
        }
    }
}

fn read_key(bytes: &[u8]) -> Option<[u8; 32]> {
    if bytes.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(bytes);
    Some(key)
}

pub(crate) fn read_display(plist: &Plist) -> Option<Display> {
    let display = plist
        .get("displays")
        .and_then(Plist::as_array)
        .and_then(|list| list.first())?;
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| display.get(key).and_then(Plist::as_i64))
            .filter(|value| *value > 0)
    };
    let width = pick(&["widthPixelsMax", "widthPixels", "width"])? as u32;
    let height = pick(&["heightPixelsMax", "heightPixels", "height"])? as u32;
    let max_fps = display
        .get("maxFPS")
        .and_then(Plist::as_i64)
        .filter(|fps| *fps > 0)
        .unwrap_or(60) as u32;
    Some(Display { width, height, max_fps })
}

fn read_identity(control: &mut Control, advert: &Advert) -> Result<[u8; 32]> {
    // A receiver that named its identity in `/info` does not have to be asked
    // again. `/pair-setup` is the *pairing* endpoint: Apple's own receivers
    // reserve it for senders they have paired with and answer 403 to everyone
    // else, so depending on it alone loses a session `/info` already enabled.
    //
    // There is a third place a receiver names itself, and it is the one an
    // iPhone reads: the `pk=` field of its mDNS advert. 小柚投屏 publishes a
    // real Ed25519 key there and thirty zero bytes in `/info`, so a sender that
    // only believes `/info` concludes "decorative key" from a receiver that may
    // be signing quite seriously. `AEROSEND_ADVERT_PK=<64 hex>` names that key
    // for one session; default off leaves every surveyed receiver on the
    // `/info` reading it has always had.
    if let Some(key) = advert_pk_override() {
        let from_info = match advert.public_key {
            Some(k) => hex_key(&k),
            None => "none".to_string(),
        };
        info!(
            advert_key = %hex_key(&key),
            info_key = %from_info,
            "verifying pair-verify against the mDNS advert's key, asked for by AEROSEND_ADVERT_PK"
        );
        return Ok(key);
    }
    if let Some(key) = advert.public_key {
        return Ok(key);
    }
    read_pairing_identity(control)?
        .ok_or_else(|| anyhow!("POST /pair-setup returned no key: the receiver neither advertises one nor pairs"))
}

/// The 32-byte Ed25519 identity the caller says the receiver's mDNS advert
/// carries, if the caller said so and it parses.
fn advert_pk_override() -> Option<[u8; 32]> {
    let text = std::env::var("AEROSEND_ADVERT_PK").ok()?;
    let text = text.trim();
    if text.len() != 64 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        tracing::warn!(
            value = %text,
            "AEROSEND_ADVERT_PK is not 64 hex digits; ignoring it"
        );
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

/// The identity a receiver hands out where it says who it is paired with, as
/// opposed to who it is to strangers. `Ok(None)` is a receiver that runs no
/// pairing endpoint at all.
fn read_pairing_identity(control: &mut Control) -> Result<Option<[u8; 32]>> {
    let headers = [("Content-Type", octet_stream()), ("User-Agent", user_agent())];
    // The bodyless question first: it is the wire every receiver that answers
    // here has been taken on, so asking it changes nothing for them.
    let response = control.http("POST", "/pair-setup", &headers, &[])?;
    if response.status == 401 || response.status == 403 {
        bail!("{NEEDS_PAIRING} 接收端要求先配对：它没有在 /info 里公布身份，也不接受未配对的配对请求。");
    }
    if let Some(key) = read_key(&response.body) {
        return Ok(Some(key));
    }
    // 乐播 8.4.32 refuses the bodyless question outright — `600 Request Body
    // Size Error` — and hands the identity over as soon as the request states a
    // TLV state. Measured on 192.168.0.37:52244, 2026-11-06: `01 00` and the
    // pair-setup-open `06 01 01 00` both answer 200 with the same 32 bytes, and
    // those are the key its pair-verify reply verifies against, while the `pk`
    // in `/info` verifies against nothing. The retry runs only where the first
    // answer held no key, which is a session that was going to fail here.
    let asked = control.http("POST", "/pair-setup", &headers, &[1, 0])?;
    asked.ok("POST /pair-setup (state)")?;
    if read_key(&asked.body).is_some() {
        info!(
            "{}",
            "the receiver gave no identity to a bodyless POST /pair-setup; the same question \
             with a state TLV answered with the key it signs pair-verify with"
        );
    }
    Ok(read_key(&asked.body))
}

/// Whether this receiver gates the session with HTTP Digest, and the challenge
/// to answer it with. Runs a full handshake of its own because the challenge
/// only appears after pairing and FairPlay, and because the connection that
/// learns it is poisoned by the 401.
fn find_digest_challenge(
    host: &str,
    port: u16,
    credentials: &Credentials,
    password: &str,
) -> Result<Option<crate::airplay::ap2::DigestChallenge>> {
    let mut probe = Control::connect(host, port)?;
    let shared = run_hap_pair_verify(&mut probe, credentials)?;
    let write_key = derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &shared);
    let read_key = derive_key(CONTROL_SALT, CONTROL_READ_INFO, &shared);
    run_fp_setup(&mut probe, true)?;
    let request = crate::airplay::ap2::Request {
        host,
        port,
        shared_secret: &shared,
        digest: None,
        password: Some(password),
        write_key: &write_key,
        read_key: &read_key,
        timing: crate::airplay::ap2::Timing::Ptp,
        // The probe owns no session, so it asks for no streams; it is here only
        // to see whether a digest gate stands in front of them.
        audio: false,
    };
    crate::airplay::ap2::probe(&mut probe, &request)
}

/// The HAP headers every pairing request carries. `X-Apple-HKP: 3` is what picks
/// the code-based exchange apart from the transient one; `AirPlay/320.20` is
/// what the receiver expects from a sender.
pub(crate) fn pairing_headers(hkp: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", octet_stream()),
        ("User-Agent", AIRPLAY_USER_AGENT.to_string()),
        ("Connection", "keep-alive".to_string()),
        ("X-Apple-HKP", hkp.to_string()),
    ]
}

/// Pair-verify against a stored identity, then switch the control channel to
/// encryption. Returns the X25519 secret the audio keys are derived from.
fn run_hap_pair_verify(control: &mut Control, credentials: &Credentials) -> Result<[u8; 32]> {
    let mut verify = HapVerify::start(credentials);
    let headers = pairing_headers("3");
    let response = control.http("POST", "/pair-verify", &headers, &verify.m1())?;
    if response.status == 401 || response.status == 403 {
        bail!(
            "{NEEDS_PAIRING} 接收端不再接受这台设备之前的配对（可能已在接收端上移除），请重新配对。"
        );
    }
    response.ok("POST /pair-verify (M1)")?;
    let answer = verify.m3(&response.body).context("POST /pair-verify (M1)")?;
    let response = control.http("POST", "/pair-verify", &headers, &answer)?;
    response.ok("POST /pair-verify (M3)")?;

    let shared_secret = verify
        .shared_secret()
        .context("pair-verify finished without a shared secret")?;
    let (write_key, read_key) = verify.control_keys()?;
    control.enable_encryption(write_key, read_key)?;
    // A plain request over the just-enabled channel separates "the channel is
    // wrong" from "the receiver refuses this request": the receiver only
    // answers 200 if it decrypted what we wrote.
    let probe = control.http("GET", "/info", &info_headers(), &[])?;
    info!(
        "encrypted /info after pair-verify: {} {} ({} bytes)",
        probe.status,
        probe.reason,
        probe.body.len()
    );
    Ok(shared_secret)
}

/// What the legacy pair-verify exchange came to.
enum VerifyOutcome {
    /// The reply verified, so the session holds a shared secret.
    Verified,
    /// The receiver took part in the exchange but signed the reply with
    /// something other than the key it advertises, so there is no secret to
    /// derive. The exchange is still completed — no key is used, but its
    /// completion is what some receivers gate their mirror SETUP on. Measured
    /// on 乐播: the SETUP before this sender's answer is `603 Handshake Auth
    /// Error`, and the same body after it is `200 OK` with a `dataPort`.
    Unverified,
    /// No exchange this sender can take part in: the method is refused
    /// (404/405/500/501) or answered 200 with a body too short to be a reply,
    /// the second shape being what a stubbed receiver hands back.
    Unsupported,
}

fn run_pair_verify(
    control: &mut Control,
    verify: &mut PairVerify,
    identity: &[u8; 32],
    identity_from_advert: bool,
) -> Result<VerifyOutcome> {
    let response = control.http(
        "POST",
        "/pair-verify",
        &[("Content-Type", octet_stream()), ("User-Agent", user_agent())],
        &verify.challenge(),
    )?;
    if response.status == 401 || response.status == 403 {
        bail!(
            "{NEEDS_PAIRING} 接收端要求配对后才会接受投屏。点“配对”，\
             输入接收端屏幕上显示的四位码即可。"
        );
    }
    if response.status == 404 || response.status == 405 || response.status >= 500 {
        return Ok(VerifyOutcome::Unsupported);
    }
    // What the check below answers is also what a receiver holding a
    // half-finished exchange needs to be told: its next request closes the
    // socket. The caller reconnects for `Unsupported`; `Unverified` must stay on
    // this connection, because the answer is what opens the session.
    response.ok("POST /pair-verify (M1)")?;
    if !pairing::answers_pair_verify(&response.body) {
        info!(
            "the receiver answered pair-verify with {} bytes, which is not a reply: \
             it runs no authenticated exchange",
            response.body.len()
        );
        return Ok(VerifyOutcome::Unsupported);
    }
    let (answer, verified) = match verify.finish(&response.body, identity) {
        Ok(answer) => (answer, true),
        Err(first_error) => {
            // The key we tried goes into the log, with the endpoint that handed
            // it over, because "it signs with something else" is only a verdict
            // once the reader can see which bytes were in the comparison — and
            // a receiver whose `/info` key is unusable is verified against its
            // `/pair-setup` key, which is a different claim than the old wording.
            let source = if identity_from_advert { "/info" } else { "POST /pair-setup" };
            info!(
                candidate_key = %hex_key(identity),
                reason = %first_error,
                "the receiver's pair-verify reply does not verify against the only key it \
                 offered, the one it handed over on {source}; the exchange is completed \
                 without a key and the session takes the AirPlay 1 cipher"
            );
            // A receiver can publish one key and sign with another, and there is
            // a second place it names its identity: `POST /pair-setup`, which a
            // pairing stack hands out as the pairing it has with this sender.
            // When `/info` was the first candidate that second one has never been
            // asked for, so asking it is the cell this answers. It is a request
            // on the connection the session is already using, and some receivers
            // poison the socket behind a method they do not implement, so the
            // knob names it: default off means every surveyed receiver sees
            // exactly the requests it saw before.
            if identity_from_advert && std::env::var_os("AEROSEND_AP1_PAIRING_KEY").is_some() {
                // Whatever the pairing endpoint answers is the reading, including
                // "it refuses the question as asked": 乐播投屏 8.4.32 returns 600
                // Request Body Size Error to an empty POST, which is an answer
                // about its endpoint, not a silent absence of a second key.
                match read_pairing_identity(control) {
                    Ok(Some(key)) => {
                        info!(pairing_key = %hex_key(&key), "asked POST /pair-setup for the pairing identity");
                        match verify.finish(&response.body, &key) {
                            Ok(answer) => {
                                info!(
                                    pairing_key = %hex_key(&key),
                                    "the receiver signs its pair-verify reply with the identity from \
                                     POST /pair-setup, not the one it advertised in /info: this \
                                     receiver does run a verifiable pairing stack"
                                );
                                send_pair_verify_answer(control, &answer)?;
                                return Ok(VerifyOutcome::Verified);
                            }
                            Err(_) => {
                                info!(
                                    advertised_key = %hex_key(identity),
                                    pairing_key = %hex_key(&key),
                                    "neither the advertised nor the pairing identity signs this reply: \
                                     the key it publishes is decoration"
                                );
                            }
                        }
                    }
                    Ok(None) => info!("POST /pair-setup answered with bytes that are not a 32-byte key"),
                    Err(error) => info!(
                        reason = %error,
                        "asking POST /pair-setup for the pairing identity did not reach an answer"
                    ),
                }
            }
            // Walking away from the exchange is also wrong, because completion
            // is the gate some receivers put in front of the mirror SETUP.
            // `finish_trusting` builds our side of the exchange without checking
            // the peer's.
            match verify.finish_trusting(&response.body, identity) {
                Ok(answer) => (answer, false),
                Err(error) => {
                    warn!("the pair-verify exchange could not be completed: {error:#}");
                    return Ok(VerifyOutcome::Unsupported);
                }
            }
        }
    };
    send_pair_verify_answer(control, &answer)?;
    Ok(if verified {
        VerifyOutcome::Verified
    } else {
        VerifyOutcome::Unverified
    })
}

/// M2: our half of the exchange, sent the way the receiver's own next request
/// expects to find it already complete.
fn send_pair_verify_answer(control: &mut Control, answer: &[u8]) -> Result<()> {
    let response = control.http(
        "POST",
        "/pair-verify",
        &[("Content-Type", octet_stream()), ("User-Agent", user_agent())],
        answer,
    )?;
    response.ok("POST /pair-verify (M2)")?;
    Ok(())
}

/// A 32-byte key as text the reader can line up against an `/info` dump.
fn hex_key(key: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(64);
    for byte in key {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Pair with `TRANSIENT_PIN` instead of a code: the exchange a receiver with no
/// password admits, and the only one modern macOS implements.
///
/// It ends after M4 with no identity stored; the SRP session key is what the
/// control channel is encrypted with, and its derived write key is what the
/// stream keys are built from when there is no X25519 secret.
///
/// `Ok(None)` is the receiver saying it runs no pairing at all, which an
/// AirPlay 1 module answers the same two ways an AirPlay 2 one answers pair-verify:
/// a refusal of the method, or a 200 whose body carries none of the pairing
/// fields. That answer decides the next dialect, so it is not an error.
fn run_transient_pair_setup(control: &mut Control) -> Result<Option<([u8; 32], [u8; 32])>> {
    let headers = pairing_headers("4");
    // No `/pair-pin-start` here: transient pairing has no code to show, and on
    // a receiver that has already been accepted the call only puts it back into
    // "ask the user" mode — measured on macOS, where M1 alone answers with the
    // salt and public key while M1 after a pin-start answers 470.
    let mut setup = PairSetup::start();
    let response = control.http("POST", "/pair-setup", &headers, &setup.m1_transient())?;
    info!(
        "transient pair-setup M1: {} {} ({} bytes)",
        response.status,
        response.reason,
        response.body.len()
    );
    if response.status == 404 || response.status == 405 || response.status >= 500 {
        return Ok(None);
    }
    // 470 is AirPlay's "connection authorization required": the receiver has
    // asked its user whether to admit this device, and the answer arrives on
    // that screen, not on this socket. Retrying here would only start a second
    // pairing session — the receiver allows one — so the message says what to
    // do and the next click is the retry.
    if response.status == 470 || response.status == 401 || response.status == 403 {
        // "Connection authorization required": this receiver will not start a
        // code-free pairing. Either it wants a paired identity (and will show a
        // code) or it is between attempts; the pairing dialog answers both,
        // because its first step reports a back-off as a wait.
        bail!(
            "{NEEDS_PAIRING} 接收端要求配对：点“开始配对”，然后在接收端出现四位码时输入它。             若接收端提示请等待，说明它正在冷却，按倒计时结束后再试。"
        );
    }
    decline_if_error("transient pair-setup M1", &response)?;
    response.ok("transient pair-setup M1")?;
    if !carries_pairing_challenge(&response.body) {
        info!(
            "the receiver answered pair-setup with {} bytes that carry no salt or key: \
             it runs no pairing exchange",
            response.body.len()
        );
        return Ok(None);
    }

    let m3 = setup
        .m3(&response.body, TRANSIENT_PIN)
        .map_err(|e| at("transient pair-setup M1", e))?;
    let response = control.http("POST", "/pair-setup", &headers, &m3)?;
    info!(
        "transient pair-setup M3: {} {} ({} bytes)",
        response.status,
        response.reason,
        response.body.len()
    );
    decline_if_error("transient pair-setup M3", &response)?;
    response.ok("transient pair-setup M3")?;

    let key = setup
        .transient_key(&response.body)
        .map_err(|e| at("transient pair-setup M4", e))?;
    let (write_key, read_key) = (
        derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &key),
        derive_key(CONTROL_SALT, CONTROL_READ_INFO, &key),
    );
    control.enable_encryption(write_key, read_key)?;
    Ok(Some((write_key, read_key)))
}

/// Whether a body is the M2 of a pairing exchange: the salt and the receiver's
/// SRP public key, which are what the next message is built from.
///
/// A stubbed `/pair-setup` answers 200 with nothing, and the field that tells
/// "not here" apart from "here and wrong" is whether either of them is present
/// at all — the same distinction pair-verify makes by reply length.
fn carries_pairing_challenge(body: &[u8]) -> bool {
    let Ok(pairing) = Tlv8::decode(body) else {
        return false;
    };
    pairing.value(tlv::SALT).is_some() && pairing.value(tlv::PUBLIC_KEY).is_some()
}

/// A pairing step can answer 200 with an error in TLV8; that is a refusal, not
/// a reply to continue with.
///
/// An authentication error (0x02) means the receiver is waiting for a code, so
/// it is reported as a pairing request rather than as a protocol failure.
fn decline_if_error(what: &str, response: &crate::airplay::control::Response) -> Result<()> {
    let Ok(pairing) = Tlv8::decode(&response.body) else {
        return Ok(());
    };
    if let Some(code) = pairing.error() {
        let wait = pairing
            .value(tlv::BACK_OFF)
            .and_then(|seconds| {
                // A back-off is one byte for the usual case and a little-endian
                // number when it is long enough to need two.
                match seconds.len() {
                    1 => Some(seconds[0] as u64),
                    2 => Some(u16::from_le_bytes([seconds[0], seconds[1]]) as u64),
                    _ => None,
                }
            })
            .map(|seconds| format!("，请等待 {seconds} 秒"))
            .unwrap_or_default();
        if code == 0x03 {
            bail!("接收端要求等待{wait}：前面的配对没有走完，接收端正在退避。等待结束后再点一次投屏。");
        }
        if code == 0x02 {
            bail!("{NEEDS_PAIRING} 接收端要求配对码{wait}：点“配对”，输入接收端屏幕上显示的四位码。");
        }
        bail!("{what}: {}{wait}", tlv::error_name(code));
    }
    Ok(())
}

fn at(step: &str, e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{step}: {:#}", e)
}

/// The FairPlay key message of an AirPlay 1 session, or nothing for a
/// FairPlay SAP one.
///
/// Both `fp-setup` steps are the same four-message SAP exchange an AirPlay 2
/// sender runs, truncated: the M1 select, then the 164-byte M3 key message, and
/// the receiver's answer to the M3 is the 32-byte M4 acknowledgement. That
/// reply length is the acceptance signal for the key message and worth reading:
/// `192.168.0.37:7000` answered the same 164 bytes with 0 bytes while the
/// header spelled itself an M4 and with 32 bytes once it spelled itself an M3,
/// and a receiver that does not take the key message holds no mirror key.
/// Which cipher the stream then wants is no longer a question for the
/// receiver's screen: its answer to the select decides. A receiver that derives
/// the session key from the shared factory SAP replies with that SAP's fixed
/// 142-byte certificate — the same constant this crate serves when it is the
/// receiver. Measured on `192.168.0.37:7000` (AirReceiver 3.1), three selects in
/// a row returned three different 142-byte bodies, 126–128 bytes of them
/// differing from that constant, and a second select on the same connection was
/// answered with yet another one. Its answer to the M3 is a 32-byte M4 whose
/// 20-byte payload is `M3[144..164]` copied verbatim out of our own request.
/// That is no FairPlay state machine at all: the receiver keeps no certificate
/// and signs nothing, so the one session it was shown with a genuine M3 and a
/// factory-SAP `ekey` — the only key this sender can compute — painted black,
/// and the only cell left is a session with no key material in it. That cell
/// works only if the SETUP hands over neither `ekey` nor `eiv`: an `ekey` in the
/// plist is a request to decrypt, and decrypting plaintext is noise too.
///
/// The second answer is whether the receiver holds the shared factory SAP, and
/// the third is whether it put a certificate on the wire at all. A session that
/// was opened without any pairing exchange has no key from that side either, so
/// the caller needs both facts to decide whether it can seal the stream.
/// Which framing a receiver takes its FairPlay messages in.
///
/// The framing, not the message: PigeonCast (measured `127.0.0.1:7000`,
/// 2026-11-05) answered `POST /fp-setup HTTP/1.1` with its catch-all
/// `200 OK, Content-Length: 0` and the *same bytes* in RTSP framing with the
/// 142-byte factory certificate, then accepted the key message and answered 32
/// bytes. Reading the empty http reply as "this receiver runs no FairPlay" was
/// what made that device look like a cleartext one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FpFraming {
    Http,
    Rtsp,
}

fn fp_post(control: &mut Control, framing: FpFraming, body: &[u8]) -> Result<Response> {
    let headers = [("Content-Type", octet_stream()), ("User-Agent", user_agent())];
    match framing {
        FpFraming::Http => control.http("POST", "/fp-setup", &headers, body),
        FpFraming::Rtsp => control.rtsp("POST", "/fp-setup", &headers, body),
    }
}

fn run_fp_setup(control: &mut Control, sap: bool) -> Result<(Vec<u8>, bool, bool)> {
    if sap {
        return Ok((run_fp_setup_sap(control)?, true, true));
    }
    // The opener is the standard FairPlay SAP M1. What this path used to send
    // was the same first eight bytes with a zeroed tail, and a zeroed tail is
    // exactly what made macOS answer 403 (docs/TEST-REPORT-airplay-pairing.md,
    // 四之八). A receiver that parses the opener returns its 142-byte
    // certificate; one that does not, returns nothing.
    let select = crate::airplay::fpsap::m1()?;
    let mut framing = FpFraming::Http;
    let mut response = fp_post(control, framing, &select)?;
    info!(
        "fp-setup select: {} {} ({} bytes)",
        response.status,
        response.reason,
        response.body.len()
    );
    if response.status == 403 {
        bail!("接收端拒绝了 FairPlay 握手（fp-setup 403）。");
    }
    response.ok("POST /fp-setup (select)")?;
    if response.body.is_empty() {
        let retry = fp_post(control, FpFraming::Rtsp, &select)?;
        if !retry.body.is_empty() {
            info!(
                "the FairPlay select answered nothing over http; \
                 this receiver takes fp-setup in rtsp framing"
            );
            framing = FpFraming::Rtsp;
            response = retry;
        }
    }
    // A receiver that replies with the factory certificate can be given a key it
    // will compute itself; one that replies with anything else runs no FairPlay
    // state machine, and saying so in the log is the only record this session
    // will ever have of why its frames went out in the clear.
    let factory_sap = shares_factory_sap(&response.body);
    let select_answered = !response.body.is_empty();
    if response.body.is_empty() {
        info!("the receiver answered the FairPlay select with no certificate");
    } else if !factory_sap {
        info!(
            "the receiver answered the FairPlay select with a certificate of its own \
             ({} bytes, not the factory one); it takes no part in the key exchange, \
             so this session carries none",
            response.body.len()
        );
    }

    // The key message is the FairPlay M3, and the receiver keeps whatever it
    // accepts as the input to the mirror key — so the message has to be one the
    // receiver will take. A genuine M3 is computed from the receiver's
    // challenge and is the only form an Apple sender ever puts on the wire; a
    // receiver that parses the header needs to see the M3 type and the length
    // of the payload that follows the 12-byte header, which is what the
    // synthetic fallback below spells out.
    let key_message = match crate::airplay::fpsap::m3(&response.body) {
        Ok(m3) if m3.len() == KEY_MESSAGE_LENGTH => {
            info!("fp-setup key message: FairPlay M3 built from the receiver's challenge");
            m3
        }
        Ok(other) => {
            warn!(
                "the FairPlay helper returned a {}-byte key message; \
                 sending a synthetic M3 instead",
                other.len()
            );
            synthetic_key_message()
        }
        Err(error) => {
            warn!(
                "no FairPlay M3 for this receiver's challenge ({error:#}); \
                 sending a synthetic M3 instead"
            );
            synthetic_key_message()
        }
    };
    info!(
        "fp-setup key message header: {} type {} payload {} mode {}",
        &key_message[..4].iter().map(|b| char::from(*b)).collect::<String>(),
        key_message[6],
        u32::from_be_bytes(key_message[8..12].try_into().unwrap()),
        key_message[12] & 3,
    );
    let response = fp_post(control, framing, &key_message)?;
    info!(
        "fp-setup key message: {} {} ({} bytes)",
        response.status,
        response.reason,
        response.body.len()
    );
    response.ok("POST /fp-setup (key message)")?;
    Ok((key_message, factory_sap, select_answered))
}

/// True when a receiver's answer to the FairPlay select is the certificate of
/// the shared factory SAP, which is the only SAP this sender has.
///
/// The certificate is 142 bytes: the 12-byte FPLY header, then `02 <mode>` and
/// the 128-byte body, and the mode it answers for is in byte 13. A receiver that
/// carries the factory SAP replies with the same constant on every handshake —
/// including this crate's own receiver — while one that is not in the exchange
/// replies with a body that changes per session. No certificate at all is the factory
/// SAP case stated quietly, and is what a receiver that does not implement the
/// select answers.
fn shares_factory_sap(cert: &[u8]) -> bool {
    if cert.is_empty() {
        return true;
    }
    let replies = &crate::receiver::airplay::fp_replies::REPLIES;
    cert.get(13)
        .and_then(|mode| replies.get(*mode as usize))
        .is_some_and(|canonical| cert == *canonical)
}

/// The key message when no M3 can be computed from the receiver's challenge.
///
/// The body is random — the mirror key comes out of unwrapping the `ekey`
/// against it, so only determinism matters — but the header is the M3's own:
/// type 3, and the big-endian length of the 152 bytes that follow the 12-byte
/// header. Mode 0 keeps this sender on the transform the reference oracle
/// checked, and the receiver reads the mode out of the same byte.
fn synthetic_key_message() -> Vec<u8> {
    let mut key_message: Vec<u8> = (0..KEY_MESSAGE_LENGTH).map(|_| rand::random::<u8>()).collect();
    key_message[..4].copy_from_slice(b"FPLY");
    key_message[4] = 3;
    key_message[5] = 1;
    key_message[6] = 3;
    key_message[7] = 0;
    key_message[8..12].copy_from_slice(&((KEY_MESSAGE_LENGTH - 12) as u32).to_be_bytes());
    key_message[12] = 0;
    key_message
}

/// How this receiver spells the mirror SETUPs.
///
/// Apple's receivers take the AirPlay 2 form, `POST /setup` with a binary
/// plist. Many third-party and older receivers implement only the RTSP method
/// `SETUP`, and answer 501 (or 404/405) to the HTTP one; the request body is
/// the same plist. The first refusal decides the spelling for the whole
/// session, so only one wasted request is ever paid.
///
/// A receiver that answers a SETUP with 200 and no body has not accepted it
/// either: that is what a stub does — measured on `192.168.0.37`, whose AirPlay
/// module answered `POST /pair-verify` and `POST /fp-setup` with 200 and nothing
/// — and a session that went on behind it would be sending pictures to a
/// receiver that never opened a stream. An empty 200 therefore asks the same
/// question a 501 does: whether the other framing is the one this port speaks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupSpelling {
    /// Not yet decided: the receiver is known neither to pair nor to refuse the
    /// HTTP form, so the first SETUP tries it and falls back to RTSP.
    Undecided,
    Http,
    Rtsp,
}

/// Whether a reply leaves the SETUP question unanswered: the method refused
/// outright, or accepted with no body at all.
fn declined(response: &crate::airplay::control::Response) -> bool {
    matches!(response.status, 404 | 405 | 501)
        || ((200..300).contains(&response.status) && response.body.is_empty())
}

/// Whether a refusal carries this RTSP status code.
///
/// The ladder branches on the code rather than on a guess about the request:
/// `603 Handshake Auth Error` is the RAOP line saying the session has nothing
/// described in it, which asks for a different next request from the plain
/// refusal of a receiver that has no mirror module at all.
fn refused_with(error: &anyhow::Error, code: u16) -> bool {
    let text = error.to_string();
    text.contains(&format!("{code} ")) || text.contains(&format!("{code}:"))
}

fn session_setup(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    what: &str,
    body: &[u8],
) -> Result<crate::airplay::control::Response> {
    session_setup_transport(control, spelling, uri, what, body, None)
}

/// The SETUP, in whichever framing this receiver answers, with the media
/// endpoint optionally named in a `Transport:` header.
///
/// The header is what separates the two media dialects. A receiver that
/// negotiates streams in a plist answers with a `dataPort` it opened for TCP; a
/// receiver in the RAOP line answers the same body only when the request offers a
/// transport, and fills that transport in with the UDP ports it bound. A sender
/// that never offers one has no way to be asked.
fn session_setup_transport(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    what: &str,
    body: &[u8],
    transport: Option<&str>,
) -> Result<crate::airplay::control::Response> {
    let mut headers: Vec<(&str, String)> =
        vec![("Content-Type", binary_plist()), ("User-Agent", user_agent())];
    if let Some(value) = transport {
        headers.push(("Transport", value.to_string()));
    }
    if *spelling != SetupSpelling::Rtsp {
        let response = control.http("POST", "/setup", &headers, body)?;
        if !declined(&response) {
            *spelling = SetupSpelling::Http;
            response.ok(what)?;
            return Ok(response);
        }
        *spelling = SetupSpelling::Rtsp;
    }
    let response = rtsp_setup(control, uri, what, &headers, body)?;
    response.ok(what)?;
    Ok(response)
}

/// An RTSP SETUP, addressed the way this receiver reads it.
///
/// Apple's own senders name the session as `rtsp://host:port/<id>`; some
/// third-party receivers only answer the wildcard target `*`. The URI is tried
/// first because a receiver that does not know it can close the connection
/// outright (measured on 乐播), and a wildcard sent first would cost the session
/// before the URI form was ever asked. The wildcard is only tried after a
/// receiver answers the URI with a refusal it stays connected through — a reply
/// that ends the connection is a verdict, not an invitation to guess again.
fn rtsp_setup(
    control: &mut Control,
    uri: Option<&str>,
    what: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Result<crate::airplay::control::Response> {
    let Some(uri) = uri else {
        return control.rtsp("SETUP", "*", headers, body);
    };
    let response = control.rtsp("SETUP", uri, headers, body)?;
    if !declined(&response) {
        return Ok(response);
    }
    let closes = response
        .header("Connection")
        .is_some_and(|value| value.eq_ignore_ascii_case("close"));
    if closes {
        return Ok(response);
    }
    tracing::debug!(
        "the receiver refused the session target {uri} for {what}; asking the wildcard target"
    );
    control.rtsp("SETUP", "*", headers, body)
}

/// FairPlay SAP for an AirPlay 2 session: M1 and M3 from the helper, each
/// answered 200; a receiver that rejects M3 answers 403 with no body.
fn run_fp_setup_sap(control: &mut Control) -> Result<Vec<u8>> {
    let headers = [
        ("Content-Type", octet_stream()),
        ("User-Agent", user_agent()),
        ("X-Apple-ET", "32".to_string()),
    ];
    let m1 = crate::airplay::fpsap::m1()?;
    let response = control.rtsp("POST", "/fp-setup", &headers, &m1)?;
    response.ok("fp-setup (SAP M1)")?;
    if response.body.len() != 142 {
        bail!(
            "FairPlay M2 is {} bytes, want 142",
            response.body.len()
        );
    }
    let m3 = crate::airplay::fpsap::m3(&response.body)?;
    let response = control.rtsp("POST", "/fp-setup", &headers, &m3)?;
    response.ok("fp-setup (SAP M3)")?;
    // The mirror key of an AirPlay 2 session is derived from the pair-verify
    // secret (DataStream-…), not from a FairPlay output; there is no key
    // message to hand back.
    Ok(Vec::new())
}

/// The SETUP that hands the receiver the session's key material.
///
/// `ekey`/`eiv` are what makes this a request to decrypt, so an unencrypted
/// session does not send it at all — it has no key to hand over, and a
/// streams-less SETUP is not a request every receiver accepts (乐播 answers it
/// `500` with `Connection: close`). The mirror flags then ride on the stream
/// SETUP instead.
/// The body of the key SETUP, as a function of the compat switch alone.
///
/// Split out because a session log can only say the switch was in force; what a
/// cell needs is proof of which fields went out, and the default arm has to stay
/// byte-identical for the receivers that already work.
/// The device and OS description the captured iPhone puts in its SETUP, applied
/// to whichever SETUP this session actually sends.
///
/// On a receiver that refuses a streams-less key SETUP (`603` on 乐播) the
/// request carrying the stream is the only one it reads, so describing the
/// sender there is the same variable moved onto the request that gets answered.
fn with_apple_identity(
    body: Plist,
    fields: &crate::airplay::identity::AppleFields,
) -> Plist {
    body.set("sessionUUID", fields.session_uuid.clone())
        .set("diagnosticsAndUsage", true)
        .set("osName", fields.os_name.clone())
        .set("osVersion", fields.os_version.clone())
        .set("osBuildVersion", fields.os_build_version.clone())
        .set("sourceVersion", fields.source_version.clone())
        .set("internalBuild", fields.internal_build)
        .set("deviceID", fields.device_id.clone())
        .set("model", fields.model.clone())
        .set("name", fields.name.clone())
        .set("macAddress", fields.mac_address.clone())
}

fn key_setup_body(
    fields: Option<&crate::airplay::identity::AppleFields>,
    ekey: &[u8],
    eiv: &[u8],
) -> Plist {
    let body = Plist::dict().set("isScreenMirroringSession", true);
    match fields {
        // The captured iPhone's key SETUP carries no `statusFlags` at all, and
        // carries the device and OS description this branch adds.
        Some(fields) => with_apple_identity(body, fields)
            .set("ekey", ekey.to_vec())
            .set("eiv", eiv.to_vec()),
        None => body
            .set("statusFlags", 0i64)
            .set("ekey", ekey.to_vec())
            .set("eiv", eiv.to_vec()),
    }
}

/// The video stream entry, with or without the captured `latencyMs` and the five
/// timeline stages.
fn video_stream_entry(
    fields: Option<&crate::airplay::identity::AppleFields>,
    connection_id: u64,
) -> Plist {
    let entry = Plist::dict()
        .set("type", 110i64)
        .set("streamConnectionID", connection_id as i64);
    match fields {
        Some(fields) => entry
            .set("latencyMs", fields.latency_ms)
            .set(
                "timestampInfo",
                Plist::Array(
                    fields
                        .timestamp_stages
                        .iter()
                        .map(|stage| Plist::dict().set("name", (*stage).to_string()))
                        .collect(),
                ),
            ),
        None => entry,
    }
}

/// The mirrored audio stream entry, with or without the description the captured
/// iPhone sends.
fn audio_stream_entry(fields: Option<&crate::airplay::identity::AppleFields>, control_port: u16) -> Plist {
    let entry = Plist::dict()
        .set("type", 96i64)
        .set("ct", MIRROR_AUDIO_COMPRESSION_TYPE)
        .set("spf", MIRROR_AUDIO_SAMPLES_PER_PACKET)
        .set("controlPort", control_port as i64)
        .set("usingScreen", true);
    match fields {
        Some(_) => entry
            .set("sr", 44100i64)
            .set("audioFormat", 16777216i64)
            .set("audioMode", "default")
            .set("latencyMin", 0i64)
            .set("latencyMax", 7497i64)
            .set("redundantAudio", 2i64)
            .set("supportsDynamicStreamID", true)
            .set("isMedia", true),
        None => entry,
    }
}

fn setup_keys(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    ekey: &[u8],
    eiv: &[u8],
) -> Result<()> {
    let body = key_setup_body(crate::airplay::identity::fields(), ekey, eiv).to_bytes();
    let response = session_setup(control, spelling, uri, "SETUP (keys)", &body)?;
    // Apple's receivers name a timing endpoint; third-party ones often answer
    // zero, and this sender derives its clock locally, so a missing timing port
    // is not a reason to give up the session.
    if let Ok(plist) = response.plist("SETUP (keys)") {
        tracing::debug!("keys reply: {plist:?}");
        if plist
            .get("timingPort")
            .and_then(Plist::as_i64)
            .is_some_and(|port| port <= 0)
        {
            tracing::debug!("the receiver answered SETUP with a zero timingPort");
        }
    }
    Ok(())
}

/// The video stream SETUP, optionally naming the session's key material in the
/// stream request itself.
///
/// Apple's sender puts the key in a SETUP of its own, and a receiver that reads
/// that shape is served by it. A receiver in the clone line refuses a streams-less
/// request outright — measured on 乐播, where it answers `603` and, in the shape
/// without the mirror flags, a `500` with `Connection: close` — and such a refusal
/// is a verdict on the *shape*, not on the key: the same key material inside a
/// request that also names the stream is a request that receiver can read. So the
/// key arrives here when the dedicated SETUP would not go through.
///
/// `mirror_flags` carries `isScreenMirroringSession`/`statusFlags` on this
/// request, for a session that sent no key SETUP to announce them. The body that
/// opens the session on 乐播 after a completed pair-verify carries both flags
/// and the stream; the flags are not known to be optional, so they ride along
/// whenever there is no key SETUP to announce them.
fn setup_video_stream(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    connection_id: u64,
    mirror_flags: bool,
    keys: Option<(&[u8], &[u8; 16])>,
) -> Result<u16> {
    let mut body = Plist::dict();
    if mirror_flags {
        body = body.set("isScreenMirroringSession", true).set("statusFlags", 0i64);
    }
    if let Some((ekey, eiv)) = keys {
        body = body.set("ekey", ekey.to_vec()).set("eiv", eiv.to_vec());
    }
    let body = body
        .set(
            "streams",
            Plist::Array(vec![video_stream_entry(
                crate::airplay::identity::fields(),
                connection_id,
            )]),
        )
        .to_bytes();
    let response = session_setup(control, spelling, uri, "SETUP (stream 110)", &body)?;
    let plist = response.plist("SETUP (stream 110)")?;
    tracing::debug!("stream 110 reply: {plist:?}");
    let stream = plist
        .get("streams")
        .and_then(Plist::as_array)
        .and_then(|list| list.first())
        .ok_or_else(|| anyhow!("the stream 110 reply carries no stream"))?;
    // Masked before the check: third-party receivers write ports as unsigned
    // 16-bit integers, which a parser that sign-extends leaves negative
    // (54531 arrives as -11005).
    let port = stream
        .get("dataPort")
        .and_then(Plist::as_i64)
        .map(read_port)
        .filter(|port| *port > 0)
        .ok_or_else(|| anyhow!("the stream 110 reply carries no dataPort"))?;
    Ok(port)
}

/// The video SETUP a receiver in the RAOP line answers: the same request, but
/// negotiating the endpoint in a `Transport:` header instead of a `dataPort`.
///
/// Both sockets are bound before the request goes out, because the transport is
/// the receiver's instructions for where this sender's replies arrive — a number
/// made up in the header is a port nobody holds. The answer names the receiver's
/// own socket under `server_port`, and that is where the picture goes.
fn setup_video_transport(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
) -> Result<VideoUdp> {
    let data =
        std::net::UdpSocket::bind("0.0.0.0:0").context("cannot bind the mirror RTP socket")?;
    let rtp_port = data
        .local_addr()
        .context("the mirror RTP socket has no local address")?
        .port();
    // The transport spells its pair as consecutive ports; holding the second one
    // costs a socket and keeps the promise literal.
    let rtcp = std::net::UdpSocket::bind(("0.0.0.0", rtp_port + 1))
        .or_else(|_| std::net::UdpSocket::bind("0.0.0.0:0"))
        .context("cannot bind the mirror RTCP socket")?;
    let rtcp_port = rtcp
        .local_addr()
        .context("the mirror RTCP socket has no local address")?
        .port();
    let transport = format!(
        "RTP/AVP/UDP;unicast;client_port={rtp_port}-{rtcp_port};mode=record"
    );
    // The body is the stream the plist form asks for, sent along with the
    // transport: a receiver that reads either still knows what the port is for.
    let body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict().set("type", 110i64)]),
        )
        .to_bytes();
    let response = session_setup_transport(
        control,
        spelling,
        uri,
        "SETUP (video over UDP)",
        &body,
        Some(&transport),
    )?;
    let named = response
        .header("Transport")
        .ok_or_else(|| anyhow!("the UDP video SETUP answered with no Transport header"))?
        .to_string();
    let server_port = crate::airplay::control::transport_port(&named, "server_port").ok_or_else(
        || anyhow!("the video SETUP transport [{named}] names no server_port"),
    )?;
    let peer = (control.host(), server_port)
        .to_socket_addrs()
        .with_context(|| {
            format!(
                "cannot resolve the receiver's media port {}:{}",
                control.host(),
                server_port
            )
        })?
        .next()
        .ok_or_else(|| anyhow!("the receiver's media address resolved to nothing"))?;
    Ok(VideoUdp { data, rtcp, peer })
}

fn setup_audio_stream(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    control_port: u16,
) -> Result<(u16, u16)> {
    // The receiver picks the two ports; the sender says which codec it is going
    // to put on them and where its own retransmission port is. Apple's SETUP
    // also carries an `audioFormat` bitmask; it is left out because the only
    // value observed in captures is the AAC-ELD bit, which does not describe
    // the AAC-LC stream this sender writes.
    let body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![audio_stream_entry(
                crate::airplay::identity::fields(),
                control_port,
            )]),
        )
        .to_bytes();
    let response = session_setup(control, spelling, uri, "SETUP (stream 96)", &body)?;
    let plist = response.plist("SETUP (stream 96)")?;
    let stream = plist
        .get("streams")
        .and_then(Plist::as_array)
        .and_then(|list| list.first())
        .ok_or_else(|| anyhow!("the stream 96 reply carries no stream"))?;
    let control_port = stream
        .get("controlPort")
        .and_then(Plist::as_i64)
        .map(read_port)
        .filter(|port| *port > 0)
        .ok_or_else(|| anyhow!("the stream 96 reply has no controlPort"))?;
    let data_port = stream
        .get("dataPort")
        .and_then(Plist::as_i64)
        .map(read_port)
        .filter(|port| *port > 0)
        .ok_or_else(|| anyhow!("the stream 96 reply has no dataPort"))?;
    Ok((control_port, data_port))
}

/// The audio SETUP a receiver in the RAOP line reads: the same stream, asked for
/// with a `Transport:` header so both sides name their own sockets instead of
/// waiting for the receiver to open one.
///
/// The reason this leg is worth a session is the receiver's own behaviour: a
/// screen that stays on 「正在投屏」 forever is a player waiting for a stream it
/// never got, and 乐播 answers the plist form of the audio SETUP `604` — the
/// status code RTSP reserves for the audio server. Whether it would take the
/// datagram form is decided by the code it returns, so the probe carries its own
/// verdict and costs the user no staring.
///
/// The transport promise is only honest if the sender holds the ports it names,
/// so the second socket is bound before the request goes out; the first is the
/// retransmission socket the caller already opened.
fn setup_audio_transport(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    uri: Option<&str>,
    control_port: u16,
) -> Result<((u16, u16), std::net::UdpSocket)> {
    let rtcp = std::net::UdpSocket::bind(("0.0.0.0", control_port + 1))
        .or_else(|_| std::net::UdpSocket::bind("0.0.0.0:0"))
        .context("cannot bind the audio RTCP socket")?;
    let rtcp_port = rtcp
        .local_addr()
        .context("the audio RTCP socket has no local address")?
        .port();
    let transport = format!(
        "RTP/AVP/UDP;unicast;client_port={control_port}-{rtcp_port};mode=record"
    );
    // The stream is described both ways: the plist says what is coming (AAC,
    // sample frames per packet), the header says where datagrams land. A
    // receiver that reads only one of the two still gets a complete question.
    let body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 96i64)
                .set("ct", MIRROR_AUDIO_COMPRESSION_TYPE)
                .set("spf", MIRROR_AUDIO_SAMPLES_PER_PACKET)]),
        )
        .to_bytes();
    let response = session_setup_transport(
        control,
        spelling,
        uri,
        "SETUP (audio over UDP)",
        &body,
        Some(&transport),
    )?;
    let named = response
        .header("Transport")
        .ok_or_else(|| anyhow!("the UDP audio SETUP answered with no Transport header"))?
        .to_string();
    // RAOP fills in its pair as RTP then RTCP; the session keeps them in the
    // order the pump connects them, which is control (RTCP) then data (RTP).
    // The second half is read from what the receiver spelled rather than
    // assumed, because a receiver that returns one number has promised one port.
    let server_pair = named
        .split(';')
        .map(str::trim)
        .find(|part| part.starts_with("server_port="))
        .and_then(|part| part.split_once('='))
        .map(|(_, value)| value)
        .unwrap_or_default();
    let mut halves = server_pair.split('-').filter_map(|half| half.parse::<u16>().ok());
    let rtp = halves.next().ok_or_else(|| {
        anyhow!("the audio SETUP transport [{named}] names no server_port")
    })?;
    let server_rtcp = halves.next().unwrap_or(rtp + 1);
    Ok(((server_rtcp, rtp), rtcp))
}

/// Hands the receiver the media key the way the AirPlay 1 line that reads no
/// FairPlay key message does: an `ANNOUNCE` whose SDP body carries the AES key
/// wrapped under the fixed AirPlay public key (`a=rsaaeskey`) and the IV beside
/// it in the clear (`a=aesiv`).
///
/// Both halves are the sender's choice, so this asks nothing of the receiver —
/// it only has to be able to unwrap what arrives. A receiver that refuses the
/// announcement is a receiver that was never of that line, and the session
/// carries on with the FairPlay decision the certificate already gave; the
/// refusal is logged because it is itself an answer about the receiver.
///
/// The announcement is an RTSP request, so a session whose SETUP settled on the
/// HTTP spelling is not asked — that receiver negotiates streams with a plist,
/// which is the other line's shape of the same question.
fn announce_media_key(
    control: &mut Control,
    spelling: &SetupSpelling,
    display: Option<&Display>,
    target: &str,
    why: &str,
) -> Option<crate::airplay::announce::Announced> {
    if matches!(spelling, SetupSpelling::Http) {
        warn!(
            "this session negotiates over HTTP, where no ANNOUNCE belongs; \
             the receiver is not asked for an announced key"
        );
        return None;
    }
    let announced = match crate::airplay::announce::announce(display) {
        Ok(announced) => announced,
        Err(error) => {
            warn!("the announced key could not be built ({error:#})");
            return None;
        }
    };
    let headers = [
        ("Content-Type", "application/sdp".to_string()),
        ("User-Agent", user_agent()),
    ];
    match control.rtsp("ANNOUNCE", target, &headers, announced.sdp.as_bytes()) {
        Ok(response) => match response.ok("ANNOUNCE") {
            Ok(_) => {
                info!(
                    "the media key is announced as an SDP attribute to {target}: {} bytes of \
                     body, {why}",
                    announced.sdp.len()
                );
                Some(announced)
            }
            Err(error) => {
                warn!(
                    "the ANNOUNCE of the session key was refused at {target} ({error:#}); \
                     this receiver reads no announced key"
                );
                None
            }
        },
        Err(error) => {
            warn!("cannot ask the receiver with ANNOUNCE ({error:#})");
            None
        }
    }
}

fn start_recording(
    control: &mut Control,
    spelling: &mut SetupSpelling,
    target: &str,
) -> Result<()> {
    let headers = [("User-Agent", user_agent())];
    // The SETUPs before this one always settle the spelling, so the undecided
    // case is only a name for "the receiver never answered either form".
    let response = match *spelling {
        SetupSpelling::Http => control.http("POST", "/record", &headers, &[])?,
        SetupSpelling::Rtsp | SetupSpelling::Undecided => {
            control.rtsp("RECORD", target, &headers, &[])?
        }
    };
    response.ok("RECORD")?;
    if response.header("Audio-Latency").is_none() {
        eprintln!("aerosend: RECORD answered without Audio-Latency");
    }
    Ok(())
}

fn read_port(value: i64) -> u16 {
    (value as u64 & 0xFFFF) as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// Every name that means a spelling means exactly one spelling, and a name
    /// that means nothing selects nothing rather than guessing.
    ///
    /// The distinction is what a cell's log depends on: `AEROSEND_AP1_EKEY=rsa`
    /// and `=pkcs1` are different requests, and an unrecognised value has to be
    /// readable in the log as the default rather than as one of them.
    #[test]
    fn each_ekey_name_selects_one_spelling() {
        for name in ["", "fairplay", "FairPlay"] {
            assert_eq!(spelling_of(name), Some(EkeySpelling::Fairplay), "{name}");
        }
        for name in ["rsa", "oaep", "rsa-oaep", " OAEP "] {
            assert_eq!(spelling_of(name), Some(EkeySpelling::RsaOaep), "{name}");
        }
        for name in ["pkcs1", "rsa-pkcs1", "PKCS1"] {
            assert_eq!(spelling_of(name), Some(EkeySpelling::RsaPkcs1), "{name}");
        }
        for name in ["rsa2", "fairplay3", "plain", "0"] {
            assert_eq!(spelling_of(name), None, "{name}");
        }
    }

    /// Only the wrapped spellings carry a key, and the label round-trips back to
    /// a name the pin accepts — so a log line naming a rung can be re-run by
    /// pasting that name into the environment.
    #[test]
    fn only_a_wrapped_spelling_carries_the_key() {
        assert!(!EkeySpelling::Fairplay.wrapped());
        assert!(EkeySpelling::RsaOaep.wrapped());
        assert!(EkeySpelling::RsaPkcs1.wrapped());
        for spelling in [EkeySpelling::Fairplay, EkeySpelling::RsaOaep, EkeySpelling::RsaPkcs1] {
            assert_eq!(spelling_of(spelling.label()), Some(spelling), "{}", spelling.label());
        }
    }

    /// The default is a branch, not an absence: with no variable set the session
    /// stays on the FairPlay spelling, which is what leaves the `ekey` the 72
    /// random bytes it has always been and keeps the plaintext verdict gated the
    /// way it was gated before this switch existed. Every receiver that already
    /// works reaches the session through this branch.
    #[test]
    fn no_variable_leaves_the_ekey_on_the_fairplay_spelling() {
        assert_eq!(spelling_from(None), EkeySpelling::Fairplay);
        assert_eq!(spelling_from(Some(String::new())), EkeySpelling::Fairplay);
        assert_eq!(spelling_from(Some("bogus".into())), EkeySpelling::Fairplay);
        assert!(!spelling_from(None).wrapped());
        assert_eq!(spelling_from(Some(" pkcs1 ".into())), EkeySpelling::RsaPkcs1);
        assert_eq!(spelling_from(Some("OAEP".into())), EkeySpelling::RsaOaep);
    }

    /// The blob a session actually puts on the wire, both shapes, read out of
    /// the builder itself.
    ///
    /// The default arm is the compat guarantee in bytes: no `AEROSEND_AP1_EKEY`
    /// means 72 fresh random ones, which is what every receiver that already
    /// works was measured with. The pinned arm is the claim tomorrow's cells
    /// rest on: the blob is a real RSA block that opens back to the key the
    /// session then encrypts with — a cell that sends 72 bytes while logging a
    /// pin is not measuring this rung.
    #[test]
    fn the_session_blob_is_random_by_default_and_the_key_when_wrapped() {
        let identity = crate::receiver::airplay::crypto::RsaIdentity::raop().expect("raop key");
        let default = ekey_blob(EkeySpelling::Fairplay, None).expect("default blob");
        assert_eq!(default.len(), EKEY_LENGTH);
        assert_ne!(
            default,
            ekey_blob(EkeySpelling::Fairplay, None).expect("second default blob"),
            "the default blob is random, not a fixed placeholder"
        );
        let key = [3u8; 16];
        for spelling in [EkeySpelling::RsaOaep, EkeySpelling::RsaPkcs1] {
            let blob = ekey_blob(spelling, Some(key)).expect("wrapped blob");
            assert_eq!(blob.len(), 256, "{}", spelling.label());
            let back = match spelling {
                EkeySpelling::RsaPkcs1 => identity.unwrap_aes_key_pkcs1(&blob),
                _ => identity.unwrap_aes_key(&blob),
            }
            .expect("unwrap the session blob");
            assert_eq!(back, key.to_vec(), "{}", spelling.label());
        }
    }

    /// With the switch off, the three SETUP bodies carry exactly the keys they
    /// carried before it existed — which is what "compat only, nothing that
    /// already works may change" has to mean at this level.
    #[test]
    fn the_default_setup_bodies_carry_what_they_carried_before_the_switch() {
        let keys = key_setup_body(None, &[1u8; 4], &[2u8; 4]);
        assert_eq!(keys.get("statusFlags").and_then(Plist::as_i64), Some(0));
        assert!(keys.get("sessionUUID").is_none());
        assert!(keys.get("osName").is_none());
        assert_eq!(keys.get("ekey").and_then(Plist::as_data), Some(&[1u8; 4][..]));
        let video = video_stream_entry(None, 7);
        assert_eq!(video.get("type").and_then(Plist::as_i64), Some(110));
        assert!(video.get("latencyMs").is_none());
        assert!(video.get("timestampInfo").is_none());
        let audio = audio_stream_entry(None, 5000);
        assert_eq!(audio.get("type").and_then(Plist::as_i64), Some(96));
        assert_eq!(audio.get("controlPort").and_then(Plist::as_i64), Some(5000));
        assert!(audio.get("sr").is_none());
        assert!(audio.get("audioFormat").is_none());
    }

    /// With it on, the fields are the captured iPhone's — including the one the
    /// capture shows Apple *not* sending, `statusFlags`.
    #[test]
    fn the_apple_field_setup_bodies_carry_the_captured_fields() {
        let fields = crate::airplay::identity::AppleFields::apple();
        let keys = key_setup_body(Some(&fields), &[1u8; 4], &[2u8; 4]);
        assert!(
            keys.get("statusFlags").is_none(),
            "the captured key SETUP carries no statusFlags"
        );
        assert_eq!(keys.get("osName").and_then(Plist::as_str), Some("iPhone OS"));
        assert_eq!(
            keys.get("sessionUUID").and_then(Plist::as_str),
            Some(fields.session_uuid.as_str())
        );
        assert_eq!(keys.get("diagnosticsAndUsage").and_then(Plist::as_bool), Some(true));
        let video = video_stream_entry(Some(&fields), 7);
        assert_eq!(video.get("latencyMs").and_then(Plist::as_i64), Some(100));
        let stages: Vec<String> = video
            .get("timestampInfo")
            .and_then(Plist::as_array)
            .expect("the captured stream declares its timeline")
            .iter()
            .map(|stage| {
                stage
                    .get("name")
                    .and_then(Plist::as_str)
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(stages, ["SubSu", "BePxT", "AfPxT", "BefEn", "EmEnc"]);
        let audio = audio_stream_entry(Some(&fields), 5000);
        assert_eq!(audio.get("sr").and_then(Plist::as_i64), Some(44100));
        assert_eq!(audio.get("redundantAudio").and_then(Plist::as_i64), Some(2));
        assert_eq!(audio.get("isMedia").and_then(Plist::as_bool), Some(true));
    }

    /// A receiver that answers `/info` with `info_body`, hands out a fixed key on
    /// `/pair-setup`, and remembers every path it was asked for.
    fn receiver(info_body: Vec<u8>) -> (u16, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = request_line.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();

                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text
                        .strip_prefix("Content-Length:")
                        .or_else(|| text.strip_prefix("content-length:"))
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                if length > 0 {
                    let mut body = vec![0u8; length];
                    reader.read_exact(&mut body).unwrap();
                }
                server_asked.lock().unwrap().push(format!("{method} {path}"));

                let body = if path.ends_with("/info") {
                    info_body.clone()
                } else if path.ends_with("/pair-setup") {
                    vec![0x22u8; 32]
                } else {
                    Vec::new()
                };
                let reply =
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                if stream
                    .write_all(reply.as_bytes())
                    .and_then(|_| stream.write_all(&body))
                    .is_err()
                {
                    return;
                }
            }
        });
        (port, asked, server)
    }

    /// A receiver that already named its identity in `/info` is not asked again:
    /// `/pair-setup` is the pairing endpoint, and an Apple receiver that has not
    /// paired with this sender answers it 403 even though `/info` is open.
    #[test]
    fn an_identity_named_in_the_advert_needs_no_pairing_request() {
        let identity = [0x11u8; 32];
        let info = Plist::dict()
            .set("name", "iMac".to_string())
            .set("pk", identity.to_vec())
            .to_bytes();
        let (port, asked, server) = receiver(info);

        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let advert = read_advert(&mut control).expect("the advert parses");
        assert_eq!(advert.public_key, Some(identity), "the key comes off /info");
        assert_eq!(
            read_identity(&mut control, &advert).unwrap(),
            identity,
            "the identity is the advertised key"
        );
        assert!(
            !asked
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("/pair-setup")),
            "a receiver that named its key must not be sent to the pairing endpoint: {:?}",
            asked.lock().unwrap()
        );
        drop(control);
        let _ = server.join();
    }

    /// Ports arrive as unsigned 16-bit values in a plist that the decoder
    /// sign-extends, so a port above 32767 reads back negative. Masking before
    /// the check is what kept a real receiver's `dataPort` from being dropped.
    #[test]
    fn a_port_above_the_sign_bit_is_masked_back() {
        assert_eq!(read_port(54531), 54531);
        assert_eq!(read_port(-11005), 54531);
        assert_eq!(read_port(0x1_0000 + 7100), 7100);
    }

    /// A receiver that answers nothing in `/info` is still paired the way this
    /// sender has always done it — the fallback has to stay reachable.
    #[test]
    fn an_advert_without_an_identity_falls_back_to_pairing() {
        let info = Plist::dict().set("name", "Silent TV".to_string()).to_bytes();
        let (port, asked, server) = receiver(info);

        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let advert = read_advert(&mut control).expect("the advert parses");
        assert_eq!(advert.public_key, None, "no key was named");
        assert_eq!(
            read_identity(&mut control, &advert).unwrap(),
            [0x22u8; 32],
            "the pairing endpoint supplies the key"
        );
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("/pair-setup")),
            "the fallback ran: {:?}",
            asked.lock().unwrap()
        );
        drop(control);
        let _ = server.join();
    }

    /// A `pk` spelled as text rather than bytes — which is how the same key
    /// reaches an mDNS browser, since a TXT record has no binary — is not a key
    /// this verifier can compare a signature against. The candidate then has to
    /// come from the pairing endpoint, and the session must say so.
    #[test]
    fn an_unusable_advertised_key_leaves_the_pairing_endpoint_as_the_only_candidate() {
        let info = Plist::dict()
            .set("name", "X50".to_string())
            .set("pk", "f05232510263a4fb9733a056f0ec32b5f4fcd88229709a22ca7139bedbc635cc".to_string())
            .to_bytes();
        let (port, asked, server) = receiver(info);

        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let advert = read_advert(&mut control).expect("the advert parses");
        assert_eq!(advert.public_key, None, "a text field is not a key");
        assert_eq!(
            read_identity(&mut control, &advert).unwrap(),
            [0x22u8; 32],
            "the candidate is the pairing endpoint's key"
        );
        assert!(
            asked.lock().unwrap().iter().any(|path| path.ends_with("/pair-setup")),
            "the fallback ran: {:?}",
            asked.lock().unwrap()
        );
        drop(control);
        let _ = server.join();
    }

    /// One request off the wire, answered with 200, and the whole text it
    /// arrived as.
    ///
    /// The headers are the reason this harness exists rather than the `asked`
    /// list above: a session is addressed by its headers, so a request line that
    /// reads correctly can still end nothing.
    fn answered_request() -> (u16, thread::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut raw = Vec::new();
            let mut chunk = [0u8; 512];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                }
            }
            let reply = "RTSP/1.0 200 OK\r\nCSeq: 1\r\nContent-Length: 0\r\n\r\n";
            stream.write_all(reply.as_bytes()).ok();
            String::from_utf8_lossy(&raw).to_string()
        });
        (port, server)
    }

    /// A session that owns a control connection and nothing else, for the tests
    /// that read what it puts on that connection.
    fn ending_session(control: Control, ap2_session: Option<Ap2Session>) -> MirrorSession {
        MirrorSession {
            control,
            data_port: 0,
            video_udp: None,
            audio_ports: None,
            audio_rtcp: None,
            audio: None,
            connection_id: 0,
            aes_key: [0u8; 16],
            encrypt_video: false,
            video_key: None,
            timeline_id: 0,
            media: std::sync::Arc::new(crate::airplay::ptp::MediaClock::new()),
            ptp: None,
            ntp: None,
            event: None,
            ap2_session,
            eiv: [0u8; 16],
            shared_secret: [0u8; 32],
            display: None,
            name: "sender".to_string(),
        }
    }

    /// A receiver keeps the screen it was shown until the session that was shown
    /// it is retired by name: a `TEARDOWN` with no `Session` is a request to end
    /// no session, and the next `SETUP` then waits behind one that already
    /// finished — measured against a real macOS receiver as a five-second stall.
    #[test]
    fn an_airplay_2_teardown_names_the_session_it_ends() {
        let (port, server) = answered_request();
        let uri = format!("rtsp://127.0.0.1:{port}/4611686018427387904");
        let control = Control::connect("127.0.0.1", port).unwrap();
        let mut session = ending_session(
            control,
            Some(Ap2Session {
                uri: uri.clone(),
                id: "0F9E1D2B-3C4D-5E6F-7A8B-9C0D1E2F3A4B".to_string(),
                digest: Some(DigestChallenge {
                    realm: "airplay".to_string(),
                    nonce: "cafe".to_string(),
                }),
                password: Some("1234".to_string()),
            }),
        );
        session.teardown();

        let request = server.join().unwrap();
        assert!(
            request.starts_with(&format!("TEARDOWN {uri} RTSP/1.0")),
            "the request line is the session's own URI: {request}"
        );
        assert!(
            request.contains("Session: 0F9E1D2B-3C4D-5E6F-7A8B-9C0D1E2F3A4B"),
            "the receiver needs the id to know which session to drop: {request}"
        );
        // A password-gated receiver answers 401 to an unauthenticated request,
        // which is the same as never having asked.
        assert!(
            request.contains("Authorization: Digest "),
            "the session requests were authenticated, so this one has to be: {request}"
        );
        assert!(
            request.contains(&format!("uri=\"{uri}\"")),
            "the Digest credentials cover this URI: {request}"
        );
    }

    /// The legacy exchange never learned a `sessionUUID`, and its receivers take
    /// the request the way it has always been sent.
    #[test]
    fn a_legacy_teardown_still_asks_the_receiver_to_stop() {
        let (port, server) = answered_request();
        let control = Control::connect("127.0.0.1", port).unwrap();
        let mut session = ending_session(control, None);
        session.teardown();

        let request = server.join().unwrap();
        assert!(
            request.starts_with("TEARDOWN / RTSP/1.0"),
            "the AirPlay 1 path is unchanged: {request}"
        );
        assert!(
            !request.contains("Session:"),
            "a session id this path never saw cannot be sent: {request}"
        );
    }

    /// A receiver that answers `/fp-setup` with `cert` to the select and 32 bytes
    /// to the key message, answers every other request with 200, and remembers
    /// each request line with the body it arrived with.
    fn fairplay_receiver(
        cert: Vec<u8>,
    ) -> (
        u16,
        Arc<Mutex<Vec<(String, Vec<u8>)>>>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<(String, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut selects = 0;
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = request_line.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();

                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text
                        .strip_prefix("Content-Length:")
                        .or_else(|| text.strip_prefix("content-length:"))
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                server_asked
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body));

                let reply = if path.ends_with("/fp-setup") {
                    selects += 1;
                    if selects == 1 { cert.clone() } else { vec![0x33u8; 32] }
                } else {
                    Vec::new()
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", reply.len());
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });
        (port, asked, server)
    }

    /// What `192.168.0.37:7000` answers the select with: the factory FPLY header
    /// and mode, over a body of its own that was different on each of the three
    /// probes taken from it.
    fn device_certificate(seed: u8) -> Vec<u8> {
        let mut cert = crate::receiver::airplay::fp_replies::REPLIES[3].to_vec();
        for (index, byte) in cert.iter_mut().enumerate().skip(14) {
            *byte = (index as u8)
                .wrapping_mul(7)
                .wrapping_add(seed)
                .rotate_left(3);
        }
        cert
    }

    /// A receiver that derives the mirror key from the factory SAP is the one a
    /// sender can share that key with, and its certificate is the constant. Both
    /// halves of that rule need an anchor: the constants this crate serves as a
    /// receiver are recognised, a body that differs is not.
    #[test]
    fn a_certificate_of_the_receivers_own_is_not_the_shared_one() {
        for reply in crate::receiver::airplay::fp_replies::REPLIES {
            assert!(
                shares_factory_sap(reply),
                "the certificate of the factory SAP is a constant: {:02x?}",
                &reply[..14]
            );
        }
        assert!(
            shares_factory_sap(&[]),
            "a receiver that answers the select with nothing keeps the shared SAP"
        );

        assert!(
            !shares_factory_sap(&device_certificate(1)),
            "a per-session certificate is not the factory one"
        );
        let mut one_byte_off = crate::receiver::airplay::fp_replies::REPLIES[3].to_vec();
        let last = one_byte_off.len() - 1;
        one_byte_off[last] ^= 0x01;
        assert!(
            !shares_factory_sap(&one_byte_off),
            "one byte away is a key this sender cannot compute"
        );
    }

    /// The decision the session is built from, taken against a receiver rather
    /// than over a byte string: the same select, answered two ways, has to say
    /// two different things about the key.
    #[test]
    fn the_select_answer_says_whether_this_session_can_have_a_key() {
        for (cert, shared) in [
            (crate::receiver::airplay::fp_replies::REPLIES[3].to_vec(), true),
            (device_certificate(2), false),
        ] {
            let (port, _asked, server) = fairplay_receiver(cert.clone());
            let mut control = Control::connect("127.0.0.1", port).unwrap();
            let (key_message, factory_sap, select_answered) = run_fp_setup(&mut control, false)
                .expect("the two fp-setup steps complete");
            assert_eq!(
                key_message.len(),
                KEY_MESSAGE_LENGTH,
                "the key message is the 164-byte M3 either way"
            );
            assert_eq!(
                factory_sap, shared,
                "a factory certificate means a shared key, the receiver's own does not"
            );
            assert_eq!(
                select_answered,
                !cert.is_empty(),
                "whether the receiver put a certificate on the wire is read off its reply"
            );
            drop(control);
            let _ = server.join();
        }
    }

    /// A receiver that only knows the wildcard SETUP target still gets its
    /// session: the URI form is answered with a status the receiver stays
    /// connected through, and the same body is asked again at `*` — the spelling
    /// the receivers in the RAOP line were written against.
    #[test]
    fn a_receiver_that_only_knows_the_wildcard_is_asked_again_at_it() {
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let target = request_line
                    .split(' ')
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                seen.lock().unwrap().push(target.clone());
                let reply = if target == "*" {
                    Plist::dict().set("timingPort", 319i64).to_bytes()
                } else {
                    Vec::new()
                };
                let status = if target == "*" { "200 OK" } else { "404 Not Found" };
                let head =
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", reply.len());
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        let uri = format!("rtsp://127.0.0.1:{port}/42");
        setup_keys(&mut control, &mut spelling, Some(&uri), &[7u8; EKEY_LENGTH], &[9u8; 16])
            .expect("the wildcard rung answers the SETUP the URI rung lost");
        let targets = asked.lock().unwrap().clone();
        assert_eq!(
            targets,
            vec![uri, "*".to_string()],
            "the URI is asked first, the wildcard only after a refusal that kept the connection"
        );
        drop(control);
        let _ = server.join();
    }

    /// A receiver that answers the session URI and then ends the connection has
    /// given its verdict; the wildcard must not be sent down the socket it just
    /// closed, because on 乐播 that is the request that takes its service down.
    #[test]
    fn a_receiver_that_closes_on_the_uri_is_not_asked_the_wildcard() {
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                return;
            }
            seen.lock().unwrap().push(
                request_line
                    .split(' ')
                    .nth(1)
                    .unwrap_or_default()
                    .to_string(),
            );
            let mut length = 0usize;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let text = header.trim_end_matches(['\r', '\n']);
                if text.is_empty() {
                    break;
                }
                if let Some(value) = text.strip_prefix("Content-Length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let _ = stream.write_all(
                b"RTSP/1.0 603 Handshake Auth Error\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            );
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        let uri = format!("rtsp://127.0.0.1:{port}/42");
        let error = setup_keys(
            &mut control,
            &mut spelling,
            Some(&uri),
            &[7u8; EKEY_LENGTH],
            &[9u8; 16],
        )
        .expect_err("the receiver's 603 is a verdict the session cannot pass");
        assert!(format!("{error:#}").contains("603"), "{error:#}");
        assert_eq!(
            asked.lock().unwrap().clone(),
            vec![uri],
            "the closed connection is not handed a second request"
        );
        drop(control);
        let _ = server.join();
    }

    /// A receiver of the RAOP line is handed its key before the stream is asked
    /// for: one `ANNOUNCE`, an SDP body, the AES key wrapped under the fixed
    /// AirPlay public key and the IV beside it. This pins the request that goes
    /// out and reads it back with this binary's own receiver, so a black screen
    /// on a real one is the receiver's answer and not an unreadable body.
    #[test]
    fn a_receiver_asked_with_announce_is_handed_a_key_it_can_unwrap() {
        let (port, asked, server) = fairplay_receiver(Vec::new());
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let spelling = SetupSpelling::Rtsp;
        let announced = announce_media_key(
            &mut control,
            &spelling,
            Some(&Display {
                width: 1920,
                height: 1080,
                max_fps: 30,
            }),
            "*",
            "asked for by the test",
        )
        .expect("the harness takes the announcement");
        drop(control);

        let bodies: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(request, _)| request.starts_with("ANNOUNCE"))
            .map(|(_, body)| String::from_utf8_lossy(body).to_string())
            .collect();
        let _ = server.join();
        assert_eq!(bodies.len(), 1, "one announcement, on its own request");
        let sdp = crate::receiver::airplay::rtsp::Sdp::parse(&bodies[0])
            .unwrap_or_else(|error| panic!("the body is not an SDP a receiver reads: {error} — {body}", body = bodies[0]));
        let identity = crate::receiver::airplay::crypto::RsaIdentity::raop().unwrap();
        let key = identity
            .unwrap_aes_key(sdp.rsa_aes_key.as_ref().expect("a=rsaaeskey"))
            .expect("the announced key unwraps");
        assert_eq!(key, announced.aes_key.to_vec());
        assert_eq!(sdp.aes_iv.as_ref().expect("a=aesiv"), &announced.iv.to_vec());
    }

    /// A receiver that looks its session up by path reads an announcement only
    /// where that session lives. `AEROSEND_AP1_ANNOUNCE_SESSION` moves the target
    /// of ANNOUNCE (and of the RECORD that starts the same session) from the
    /// wildcard to the URI the SETUP binds, so a receiver that keys its sessions
    /// by path is handed a description it can find.
    #[test]
    fn an_announcement_can_be_addressed_at_the_session_it_describes() {
        let (port, asked, server) = fairplay_receiver(Vec::new());
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let spelling = SetupSpelling::Rtsp;
        let uri = format!("rtsp://127.0.0.1:{port}/42");
        let announced =
            announce_media_key(&mut control, &spelling, None, &uri, "asked for by the test");
        drop(control);
        let _ = server.join();
        assert!(announced.is_some(), "the harness takes the announcement");
        let line = asked
            .lock()
            .unwrap()
            .iter()
            .find(|(request, _)| request.starts_with("ANNOUNCE"))
            .map(|(request, _)| request.clone())
            .expect("the announcement was sent");
        assert!(
            line.starts_with(&format!("ANNOUNCE {uri}")),
            "the description is addressed at the session its URI names: {line}"
        );
    }

    /// The announcement belongs to the RTSP line; a session that settled on the
    /// HTTP spelling is not asked with a method its receiver never named.
    #[test]
    fn a_session_on_the_http_spelling_is_not_announced() {
        let (port, asked, server) = fairplay_receiver(Vec::new());
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let announced = announce_media_key(
            &mut control,
            &SetupSpelling::Http,
            None,
            "*",
            "asked for by the test",
        );
        drop(control);
        let names: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .map(|(request, _)| request.clone())
            .collect();
        let _ = server.join();
        assert!(announced.is_none(), "the HTTP line is not asked");
        assert!(
            names.iter().all(|name| !name.starts_with("ANNOUNCE")),
            "no ANNOUNCE on a session that negotiates with plists: {names:?}"
        );
    }

    /// A cleartext session is not plaintext frames behind an encrypted SETUP: a
    /// receiver handed an `ekey` decrypts whatever follows, so the key material
    /// has to be absent — and so does the keys-only SETUP itself, because a
    /// streams-less SETUP is a request some receivers reject by closing the
    /// connection (measured on 乐播: `500 Internal Server Error`,
    /// `Connection: close`). The mirror flags ride on the stream SETUP instead.
    #[test]
    fn a_session_without_key_material_asks_for_the_stream_alone() {
        let (port, asked, server) = fairplay_receiver(Vec::new());
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        // The harness answers a SETUP with nothing, so the reply is not the
        // subject here; the request that went out is.
        let _ = setup_video_stream(&mut control, &mut spelling, None, 42, true, None);
        drop(control);

        let bodies: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(request, _)| request.starts_with("SETUP"))
            .map(|(_, body)| body.clone())
            .collect();
        assert_eq!(bodies.len(), 1, "one SETUP: the stream, nothing before it");
        let clear = Plist::parse(&bodies[0]).unwrap();
        assert!(
            clear.get("ekey").is_none() && clear.get("eiv").is_none(),
            "a session with no key to share asks for none"
        );
        assert!(
            clear.get("isScreenMirroringSession").is_some(),
            "it is still the mirror session the receiver was told to open"
        );
        assert_eq!(
            clear.get("statusFlags").and_then(Plist::as_i64),
            Some(0),
            "the flags an AirPlay 1 SETUP carries travel with the stream"
        );
        let _ = server.join();
    }

    /// 乐播投屏 answers a SETUP whose only subject is the key — with `603`, and
    /// sometimes with a closed socket — so the session has to put the same
    /// material in the request that names the stream, the one it does answer with
    /// a `dataPort`. This pins the folded body: the key, the IV and the stream in
    /// one plist, because a receiver that reads one request reads the shape it
    /// was built for.
    #[test]
    fn a_receiver_that_refuses_a_key_setup_alone_is_given_the_key_with_its_stream() {
        let (port, asked, server) = fairplay_receiver(Vec::new());
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        let _ = setup_video_stream(
            &mut control,
            &mut spelling,
            None,
            42,
            true,
            Some((&[7u8; EKEY_LENGTH][..], &[9u8; 16])),
        );
        drop(control);

        let bodies: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(request, _)| request.starts_with("SETUP"))
            .map(|(_, body)| body.clone())
            .collect();
        assert_eq!(bodies.len(), 1, "the folded session is one SETUP");
        let folded = Plist::parse(&bodies[0]).unwrap();
        assert_eq!(
            folded.get("ekey").and_then(Plist::as_data),
            Some(&[7u8; EKEY_LENGTH][..]),
            "the key material the receiver needs is in the request it answers"
        );
        assert_eq!(
            folded.get("eiv").and_then(Plist::as_data),
            Some(&[9u8; 16][..]),
            "and so is the initial vector the media is sealed with"
        );
        assert_eq!(
            folded
                .get("streams")
                .and_then(Plist::as_array)
                .and_then(|list| list.first())
                .and_then(|stream| stream.get("streamConnectionID"))
                .and_then(Plist::as_i64),
            Some(42),
            "without losing the stream the receiver hands a port for"
        );
        let _ = server.join();
    }

    /// The receiver 当贝投屏I7 answers as, measured on `192.168.0.37`:
    /// `GET /info` describes a mirror (`displays` in the plist) and names its
    /// `pk`, while `POST /pair-verify`, `POST /pair-setup` and `POST /fp-setup`
    /// all answer 200 with an empty body — a module that runs no authentication
    /// at all. The mirror SETUPs are the only requests it is given a real
    /// answer for, and they are answered over RTSP after the HTTP form is
    /// declined, which is the fallback this harness exists to pin.
    ///
    /// `select` is what the FairPlay select is answered with, because that is the
    /// one reply that separates the two unauthenticated receivers measured so
    /// far: AirReceiver 3.1 answered it with nothing, while 当贝投屏I7 answered
    /// 142 bytes of the factory SAP and then 32 bytes to the key message, so it
    /// holds a key this sender can name.
    fn unauthenticated_receiver(
        select: Vec<u8>,
    ) -> (
        u16,
        Arc<Mutex<Vec<(String, Vec<u8>)>>>,
        thread::JoinHandle<()>,
    ) {
        let identity = [0x5au8; 32];
        let info = Plist::dict()
            .set("name", "当贝投屏I7".to_string())
            .set("pk", identity.to_vec())
            .set("model", "AppleTV2,1".to_string())
            .set("vv", 2i64)
            .to_bytes();
        let keys_reply = Plist::dict().set("timingPort", 319i64).to_bytes();
        let stream_reply = Plist::dict()
            .set(
                "streams",
                Plist::Array(vec![Plist::dict().set("dataPort", 7100i64)]),
            )
            .to_bytes();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<(String, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let mut setups = 0;
            // A real receiver serves each connection it is given, and a session
            // that walks away from a half-finished pairing comes back on a new
            // one. The harness has to survive that or it tests our socket count
            // instead of the handshake.
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // FairPlay restarts from the select on every connection, so the
                // step counter belongs to the connection, not the listener.
                let mut selects = 0;
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                        break;
                    }
                    let mut parts = request_line.split(' ');
                    let method = parts.next().unwrap_or_default().to_string();
                    let path = parts.next().unwrap_or_default().to_string();

                    let mut length = 0usize;
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 {
                            return;
                        }
                        let text = header.trim_end_matches(['\r', '\n']);
                        if text.is_empty() {
                            break;
                        }
                        if let Some(value) = text
                            .strip_prefix("Content-Length:")
                            .or_else(|| text.strip_prefix("content-length:"))
                        {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let request = format!("{method} {path}");
                    let names_stream = Plist::parse(&body)
                        .ok()
                        .and_then(|plist| plist.get("streams").map(|_| ()))
                        .is_some();
                    server_asked
                        .lock()
                        .unwrap()
                        .push((request.clone(), body));

                    let reply = match request.as_str() {
                        "GET /info" => info.clone(),
                        // The stubbed pair-verify and pair-setup fall through to
                        // the empty 200 below, as they do on the device.
                        "POST /fp-setup" => {
                            selects += 1;
                            if selects == 1 {
                                select.clone()
                            } else {
                                vec![0u8; 32]
                            }
                        }
                        // Either SETUP target: this device reads the session the
                        // body describes, not the spelling of the target. A body
                        // naming `streams` is the stream SETUP; one without is
                        // the keys SETUP an encrypted session sends first.
                        _ if method == "SETUP" => {
                            setups += 1;
                            if names_stream {
                                stream_reply.clone()
                            } else {
                                keys_reply.clone()
                            }
                        }
                        _ => Vec::new(),
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nAudio-Latency: 11025\r\nContent-Length: {}\r\n\r\n",
                        reply.len()
                    );
                    if stream
                        .write_all(head.as_bytes())
                        .and_then(|_| stream.write_all(&reply))
                        .is_err()
                    {
                        break;
                    }
                }
                // The session this harness exists for is over once its SETUP
                // has been answered and the client let go of the socket (one for
                // a cleartext session, two for an encrypted one); the listener
                // then stops, so the test's `join` returns.
                if setups >= 1 {
                    break;
                }
            }
        });
        (port, asked, server)
    }

    /// The cell that was missing: a receiver that pairs with nobody still gets
    /// a session, because running no authentication is an AirPlay 1 dialect
    /// rather than a failure. Before this, `POST /pair-verify` answered with
    /// nothing and the sender stopped there with "reply is 0 bytes".
    #[test]
    fn a_receiver_that_runs_no_pairing_still_opens_an_airplay_1_session() {
        let (port, asked, server) = unauthenticated_receiver(Vec::new());
        let session = MirrorSession::open("127.0.0.1", port, None)
            .expect("an unauthenticated receiver still takes a session");
        // Read the log and release it before the assertions: the server thread
        // writes to the same mutex, and a guard held across `join` deadlocks.
        let (requests, setups): (Vec<String>, Vec<Vec<u8>>) = {
            let recorded = asked.lock().unwrap();
            (
                recorded
                    .iter()
                    .map(|(request, _)| request.clone())
                    .collect(),
                recorded
                    .iter()
                    .filter(|(request, _)| request.starts_with("SETUP "))
                    .map(|(_, body)| body.clone())
                    .collect(),
            )
        };

        assert_eq!(
            session.data_port, 7100,
            "the picture port comes from the RTSP SETUP reply: {requests:?}"
        );
        assert!(
            session.video_key.is_none() && session.ap2_session.is_none(),
            "a receiver with no pairing exchange is not an AirPlay 2 session"
        );
        // The same receiver answers the FairPlay select with nothing either, and
        // a session with no pairing and no certificate has no key in it from any
        // source — so it must not name one in its SETUP.
        assert!(
            !session.encrypt_video,
            "a receiver that pairs with nobody and names no certificate gets plaintext"
        );
        for expected in ["POST /pair-verify", "POST /pair-setup", "POST /fp-setup", "POST /setup", "RECORD *"]
        {
            assert!(
                requests.iter().any(|request| request == expected),
                "the handshake ran to the end and asked {expected}: {requests:?}"
            );
        }
        // A cleartext session has no key to hand over, so the stream is its only
        // SETUP — the keys-only request is the one such receivers reject by
        // closing the socket (乐播: 500 + `Connection: close`).
        assert_eq!(setups.len(), 1, "the stream SETUP is the only one");
        let stream = Plist::parse(&setups[0]).expect("the SETUP carries a plist");
        assert!(
            stream.get("ekey").is_none() && stream.get("eiv").is_none(),
            "the SETUP the receiver was given names no key material"
        );
        assert!(
            stream
                .get("isScreenMirroringSession")
                .and_then(Plist::as_bool)
                .is_some_and(|flag| flag),
            "the flags the keys SETUP would have carried ride along: {stream:?}"
        );
        assert_eq!(
            stream
                .get("streams")
                .and_then(Plist::as_array)
                .and_then(|list| list.first())
                .and_then(|entry| entry.get("type"))
                .and_then(Plist::as_i64),
            Some(110),
            "the picture stream is the one the reply handed a port for"
        );
        drop(session);
        let _ = server.join();
    }

    /// The other half of 当贝投屏I7, measured on `192.168.0.37`: it runs no
    /// pairing exchange at all, yet answers the FairPlay select with 142 bytes of
    /// the factory SAP and the key message with 32, so it does hold the
    /// mirroring key — and it closed the control connection before answering a
    /// cleartext session's `SETUP *`, so a stream with no key material is refused
    /// outright. What the same device did with the key hashed against a zeroed
    /// secret is on record from the screen: 22:26 mirrored normally, so this is
    /// the shape it computes, and a session with no pairing has to hand it the
    /// zeros rather than nothing.
    #[test]
    fn a_keyless_receiver_holding_the_factory_sap_mirrors_under_a_zeroed_secret() {
        let select = crate::receiver::airplay::fp_replies::REPLIES[0].to_vec();
        let (port, asked, server) = unauthenticated_receiver(select);
        let session = MirrorSession::open("127.0.0.1", port, None)
            .expect("a receiver holding the factory SAP takes an encrypted session");

        let setups: Vec<Vec<u8>> = {
            let recorded = asked.lock().unwrap();
            recorded
                .iter()
                .filter(|(request, _)| request.starts_with("SETUP "))
                .map(|(_, body)| body.clone())
                .collect()
        };

        assert!(
            session.encrypt_video,
            "the select answered with the factory certificate, so this receiver decrypts"
        );
        assert_ne!(
            session.aes_key,
            [0u8; 16],
            "the FairPlay unwrap of the session's own key message made a key"
        );
        // A receiver that refuses a keyless SETUP is a receiver expecting one that
        // names its key material.
        assert_eq!(setups.len(), 2, "keys first, then the picture stream");
        let keys = Plist::parse(&setups[0]).expect("the keys SETUP carries a plist");
        assert!(
            keys.get("ekey").is_some() && keys.get("eiv").is_some(),
            "an encrypted session names the key material the receiver unwraps"
        );

        // The keystream the pictures are sealed with. Both shapes are derivable
        // from what the session holds; the zeroed one is the shape the device was
        // seen rendering, so it is the default, and the difference between them is
        // exactly the black screen that the other one costs.
        assert_eq!(session.shared_secret, [0u8; 32]);
        let connection_id = session.connection_id.to_string();
        let (zeroed, zeroed_iv) =
            crate::airplay::mirror::stream_keys(&session.aes_key, &session.shared_secret, &connection_id)
                .expect("the shape the receiver was seen decrypting");
        let (unhashed, _) =
            crate::airplay::mirror::stream_keys(&session.aes_key, &[], &connection_id)
                .expect("the shape being ruled out is a keystream too");
        assert_ne!(
            zeroed, unhashed,
            "a zeroed secret and no secret at all are different inputs"
        );
        assert_ne!(zeroed, zeroed_iv);
        drop(session);
        let _ = server.join();
    }

    /// A receiver that completes pair-verify without being able to sign it, and
    /// gates its mirror stream on the exchange having been completed: 乐播,
    /// measured on `192.168.0.37:52266`. Its `/info` names a key it does not
    /// sign with (22 bytes padded with ten zeros), its reply to pair-verify is
    /// 96 bytes that do not verify, and the connection that carried the
    /// exchange answers the stream SETUP `200` with a `dataPort` only after
    /// this sender's M3 has gone out — before it, a body naming `streams` is
    /// `603 Handshake Auth Error`.
    ///
    /// The harness serves one connection on purpose: a session that walks away
    /// from the exchange, or opens a fresh connection for the SETUP, cannot
    /// finish here — which is the regression this pins.
    #[test]
    fn a_receiver_that_gates_its_stream_on_a_completed_pair_verify_gets_one() {
        let identity = [0x5au8; 32];
        let info = Plist::dict()
            .set("name", "乐播投屏".to_string())
            .set("pk", identity.to_vec())
            .set("model", "AppleTV3,2".to_string())
            .set("vv", 2i64)
            .to_bytes();
        // The receiver's own port arrives sign-extended as a negative integer.
        let stream_reply = Plist::dict()
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("dataPort", -23977i64)]),
            )
            .to_bytes();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut paired = false;
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = request_line.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text
                        .strip_prefix("Content-Length:")
                        .or_else(|| text.strip_prefix("content-length:"))
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                server_asked.lock().unwrap().push(format!("{method} {path}"));

                let is_setup =
                    method == "SETUP" || (method == "POST" && path == "/setup");
                let gated = is_setup && !paired;
                let reply = if gated {
                    Vec::new()
                } else {
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/info") => info.clone(),
                        // The M1 is the message that opens with 1; its reply is
                        // 96 bytes the advertised key does not sign.
                        ("POST", "/pair-verify") if body.first() == Some(&1) => {
                            let mut reply = vec![0x11u8; 32];
                            reply.extend_from_slice(&[0u8; 64]);
                            reply
                        }
                        // Our M3: the exchange is now complete, which is all this
                        // receiver checks.
                        ("POST", "/pair-verify") => {
                            paired = true;
                            Vec::new()
                        }
                        _ if is_setup => stream_reply.clone(),
                        _ => Vec::new(),
                    }
                };
                let status = if gated { "603 Handshake Auth Error" } else { "200 OK" };
                let head =
                    format!("RTSP/1.0 {status}\r\nContent-Length: {}\r\n\r\n", reply.len());
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });

        let session = MirrorSession::open("127.0.0.1", port, None)
            .expect("the exchange the receiver gates on was completed on its connection");
        let requests = asked.lock().unwrap().clone();

        assert_eq!(
            session.data_port, 41559,
            "the sign-extended dataPort is masked back to the receiver's port: {requests:?}"
        );
        assert!(
            !session.encrypt_video,
            "a reply that does not verify leaves no key, so the stream is cleartext"
        );
        assert_eq!(session.shared_secret, [0u8; 32]);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.as_str() == "POST /pair-verify")
                .count(),
            2,
            "the exchange was answered, not abandoned: {requests:?}"
        );
        let setups: Vec<_> = requests
            .iter()
            .filter(|request| request.starts_with("SETUP "))
            .collect();
        assert_eq!(setups.len(), 1, "one SETUP, the stream itself: {requests:?}");
        assert!(
            setups[0].starts_with(&format!("SETUP rtsp://127.0.0.1:{port}/")),
            "the legacy exchange addresses the session by URI: {requests:?}"
        );
        drop(session);
        let _ = server.join();
    }

    /// The same receiver in the state the RAOP line puts it in: it answers a
    /// stream SETUP `603 Handshake Auth Error` while nothing has described the
    /// session, and `200` with a port from the moment an `ANNOUNCE` has been
    /// accepted. Measured on 乐播 on `192.168.0.37:52244`, where the refusal
    /// arrived with no key material in the request at all — so the answer is
    /// about the missing description, and the sender that gives up on the
    /// session instead of describing it reports a handshake failure the
    /// receiver never issued.
    #[test]
    fn a_receiver_that_binds_only_after_the_stream_is_described_is_announced_to() {
        let identity = [0x5au8; 32];
        let info = Plist::dict()
            .set("name", "投屏电视S3".to_string())
            .set("pk", identity.to_vec())
            .set("model", "AppleTV3,2".to_string())
            .set("vv", 2i64)
            .to_bytes();
        let stream_reply = Plist::dict()
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("dataPort", 41559i64)]),
            )
            .to_bytes();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let bodies: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let (server_asked, server_bodies, server_info, server_stream) = (
            Arc::clone(&asked),
            Arc::clone(&bodies),
            info.clone(),
            stream_reply.clone(),
        );
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut described = false;
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = request_line.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                server_asked.lock().unwrap().push(format!("{method} {path}"));
                let (status, reply) = match (method.as_str(), path.as_str()) {
                    ("GET", "/info") => ("200 OK", server_info.clone()),
                    // The same unsigned exchange the receiver on the wire gives:
                    // an M1 reply whose signature does not verify against the
                    // advertised key, so the session falls back to the legacy
                    // line — which is where the description rule lives.
                    ("POST", "/pair-verify") if body.first() == Some(&1) => {
                        let mut reply = vec![0x11u8; 32];
                        reply.extend_from_slice(&[0u8; 64]);
                        ("200 OK", reply)
                    }
                    ("POST", "/pair-verify") => ("200 OK", Vec::new()),
                    // The announcement is the description this receiver waits
                    // for; it carries the key in the body it is not asked to
                    // parse here.
                    ("ANNOUNCE", _) => {
                        described = true;
                        server_bodies.lock().unwrap().push(body.clone());
                        ("200 OK", Vec::new())
                    }
                    ("SETUP", _) if described => ("200 OK", server_stream.clone()),
                    ("SETUP", _) => ("603 Handshake Auth Error", Vec::new()),
                    ("RECORD", _) => ("200 OK", Vec::new()),
                    _ => ("200 OK", Vec::new()),
                };
                let head =
                    format!("RTSP/1.0 {status}\r\nContent-Length: {}\r\n\r\n", reply.len());
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });

        let session = MirrorSession::open("127.0.0.1", port, None)
            .expect("the stream is bound once the session has been given its description");
        let requests = asked.lock().unwrap().clone();

        assert_eq!(
            session.data_port, 41559,
            "the port arrives on the request that followed the announcement: {requests:?}"
        );
        assert!(
            session.encrypt_video,
            "a session that was handed a key is not sealed in the clear"
        );
        // The body the receiver was given is the only claim about the key, so it
        // has to be the one the media is sealed with — read back through the
        // unwrap a receiver of this line performs.
        let announced = bodies
            .lock()
            .unwrap()
            .first()
            .expect("the announcement went out on this connection")
            .clone();
        let text = String::from_utf8_lossy(&announced);
        let wrapped = text
            .lines()
            .find_map(|line| line.strip_prefix("a=rsaaeskey:"))
            .expect("the body names the wrapped key");
        let identity = crate::receiver::airplay::crypto::RsaIdentity::raop().unwrap();
        let unwrapped = identity
            .unwrap_aes_key(
                &crate::receiver::airplay::crypto::base64_decode(wrapped.trim()).unwrap(),
            )
            .expect("the announced key unwraps");
        assert_eq!(
            unwrapped,
            session.aes_key.to_vec(),
            "the media is sealed with the key the receiver was handed"
        );
        let order: Vec<_> = requests
            .iter()
            .filter(|request| {
                request.starts_with("SETUP ") || request.starts_with("ANNOUNCE ")
            })
            .map(|request| request.split(' ').next().unwrap().to_string())
            .collect();
        assert_eq!(
            order,
            vec!["SETUP", "ANNOUNCE", "SETUP"],
            "the refusal is answered by the description, then the bind is asked \
             again on the same connection: {requests:?}"
        );
        drop(session);
        let _ = server.join();
    }

    /// A receiver that answers `GET /info` only when the request names the
    /// plist it wants back, and keeps every raw request so the headers can be
    /// read afterwards. This is the shape measured on `192.168.0.37:40479`
    /// (当贝投屏I7): the bare request got no bytes at all, and the same request
    /// with `Accept: application/x-apple-binary-plist` got 200 and an 836-byte
    /// plist containing `displays`.
    fn gated_info_receiver(
        identity: [u8; 32],
    ) -> (
        u16,
        Arc<Mutex<Vec<String>>>,
        thread::JoinHandle<()>,
    ) {
        let info = Plist::dict()
            .set("name", "当贝投屏I7".to_string())
            .set("pk", identity.to_vec())
            .set("model", "AppleTV2,1".to_string())
            .to_bytes();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut request = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = line.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text
                        .strip_prefix("Content-Length:")
                        .or_else(|| text.strip_prefix("content-length:"))
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    request.push_str(text);
                    request.push('\n');
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                server_asked.lock().unwrap().push(request.clone());

                // The gate the device was measured with: it describes itself to
                // a request that asks for its own format, and to nobody else.
                let asks_for_plist = request.contains("Accept: application/x-apple-binary-plist");
                let reply = if request.starts_with("GET /info") && asks_for_plist {
                    info.clone()
                } else {
                    Vec::new()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    reply.len()
                );
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });
        (port, asked, server)
    }

    /// The first request of the handshake is the one a receiver can refuse by
    /// staying quiet, so the header that opens its answer has to be ours, not a
    /// detail of the diagnostic probes.
    #[test]
    fn the_advert_is_asked_in_the_form_the_receiver_answers() {
        let identity = [0x77u8; 32];
        let (port, asked, server) = gated_info_receiver(identity);
        let mut control = Control::connect("127.0.0.1", port).unwrap();

        let advert = read_advert(&mut control).expect("the gated receiver describes itself");
        assert_eq!(
            advert.public_key,
            Some(identity),
            "the identity comes from the plist the header unlocked"
        );
        assert_eq!(advert.name, "当贝投屏I7");

        // The negative anchor: the same receiver answers the request without
        // that header with nothing, so the assertion above is about the header
        // and not about a stub that says yes either way.
        let bare = control
            .http("GET", "/info", &[("User-Agent", user_agent())], &[])
            .expect("the receiver still takes the bare request");
        assert!(
            bare.body.is_empty(),
            "the gate really does go quiet without the Accept header: {} bytes",
            bare.body.len()
        );

        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "the advert then the bare probe");
        assert!(
            requests[0].contains("Accept: application/x-apple-binary-plist"),
            "the wire carries the header, not just the code that builds it:\n{}",
            requests[0]
        );
        assert!(
            !requests[1].contains("Accept:"),
            "the second request is the one without it:\n{}",
            requests[1]
        );
        drop(control);
        let _ = server.join();
    }

    /// A receiver whose HTTP layer is a catch-all: every HTTP request gets
    /// `200 OK, Content-Length: 0` and the real answers live behind RTSP
    /// framing. Measured shape of PigeonCast on `127.0.0.1:7000`.
    fn rtsp_dialect_receiver(
        identity: [u8; 32],
    ) -> (
        u16,
        Arc<Mutex<Vec<String>>>,
        thread::JoinHandle<()>,
    ) {
        let info = Plist::dict()
            .set("name", "PigeonCast_X-Books".to_string())
            .set("pk", identity.to_vec())
            .set(
                "displays",
                Plist::Array(vec![Plist::dict()
                    .set("width", 1920i64)
                    .set("height", 1080i64)
                    .set("maxFPS", 30i64)]),
            )
            .to_bytes();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server_asked = Arc::clone(&asked);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut request = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = line.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    request.push_str(text);
                    request.push('\n');
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                server_asked.lock().unwrap().push(request.clone());
                // The dialect as measured: HTTP says nothing about itself, the
                // RTSP-framed question is the one that gets an advert.
                let (head, reply) = if request.starts_with("GET /info RTSP/1.0") {
                    (
                        format!(
                            "RTSP/1.0 200 OK\r\nContent-Type: application/x-apple-binary-plist\r\nCSeq: 1\r\nContent-Length: {}\r\n\r\n",
                            info.len()
                        ),
                        info.clone(),
                    )
                } else {
                    (
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string(),
                        Vec::new(),
                    )
                };
                if stream
                    .write_all(head.as_bytes())
                    .and_then(|_| stream.write_all(&reply))
                    .is_err()
                {
                    return;
                }
            }
        });
        (port, asked, server)
    }

    /// The screen size and pairing identity come out of the advert, so a
    /// receiver that only answers in RTSP framing has to be asked that way
    /// before the session is built on it — otherwise the first request of the
    /// handshake reads as a device that describes itself to nobody.
    #[test]
    fn an_http_catchall_receiver_is_read_through_rtsp_framing() {
        let identity = [0x2au8; 32];
        let (port, asked, server) = rtsp_dialect_receiver(identity);
        let mut control = Control::connect("127.0.0.1", port).unwrap();

        let advert = read_advert(&mut control).expect("the advert comes from the rtsp framing");
        assert_eq!(advert.name, "PigeonCast_X-Books");
        assert_eq!(advert.public_key, Some(identity));
        let display = advert.display.expect("the panel comes with it");
        assert_eq!(
            (display.width, display.height, display.max_fps),
            (1920, 1080, 30),
            "the size the mirror encodes at is the one in the rtsp-framed advert"
        );

        // The negative anchor: the HTTP half really is a catch-all, so the
        // advert above came from the retry and not from a stub that says yes
        // to both framings.
        let bare = control
            .http("GET", "/info", &info_headers(), &[])
            .expect("the receiver still takes the http request");
        assert!(
            bare.body.is_empty(),
            "http stays empty either way: {} bytes",
            bare.body.len()
        );

        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 3, "http, rtsp retry, then the probe");
        assert!(
            requests[0].starts_with("GET /info HTTP/1.1"),
            "asked over http first:\n{}",
            requests[0]
        );
        assert!(
            requests[1].starts_with("GET /info RTSP/1.0"),
            "then in the framing it answers:\n{}",
            requests[1]
        );
        drop(control);
        let _ = server.join();
    }

    /// The receiver that negotiates media only in a `Transport:` header, in the
    /// shape PigeonCast was measured answering: a stream plist gets 400, and the
    /// same request carrying a transport gets the UDP port it just bound plus a
    /// session id.
    fn transport_only_receiver(
        offered: Arc<Mutex<Option<String>>>,
    ) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut transport = None;
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = header.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some(value) = text.strip_prefix("Transport:") {
                        transport = Some(value.trim().to_string());
                    } else if let Some(value) = text.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                if length > 0 && reader.read_exact(&mut body).is_err() {
                    return;
                }
                let reply = if !request_line.starts_with("SETUP") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string()
                } else if let Some(value) = transport {
                    *offered.lock().unwrap() = Some(value);
                    "HTTP/1.1 200 OK\r\nSession: DEADBEEF\r\nTransport: RTP/AVP/UDP;\
                     unicast;mode=record;timing_port=6011;control_port=6010;server_port=6009\
                     \r\nContent-Length: 0\r\n\r\n"
                        .to_string()
                } else {
                    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                if stream.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        (port, server)
    }

    /// A receiver with no handler for a stream plist is not a receiver with no
    /// screen: it asked for the media in the legacy header, and the sender that
    /// stops at the 400 refuses a session the receiver offered.
    #[test]
    fn a_transport_only_receiver_is_given_its_video_over_udp() {
        let offered: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let (port, server) = transport_only_receiver(Arc::clone(&offered));
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        assert!(
            setup_video_stream(&mut control, &mut spelling, None, 42, false, None).is_err(),
            "the plist form is the one this receiver does not implement"
        );
        let udp = setup_video_transport(&mut control, &mut spelling, None)
            .expect("the transport form");
        assert_eq!(
            udp.peer.port(),
            6009,
            "the picture goes to the port the answer named"
        );
        assert!(udp.peer.ip().is_loopback(), "on the receiver's own address");
        let sent = offered
            .lock()
            .unwrap()
            .clone()
            .expect("the request offered a transport");
        assert!(
            sent.contains("mode=record"),
            "the sender records, as the receiver's own answer says: {sent}"
        );
        assert_eq!(
            crate::airplay::control::transport_port(&sent, "client_port"),
            Some(udp.data.local_addr().unwrap().port()),
            "the client ports named are sockets this sender actually holds"
        );
        drop(control);
        let _ = server.join();
    }

    /// The audio leg of the same dialect. A receiver that reads only a transport
    /// is asked for its stream the same way, and the pair the answer names comes
    /// back in the order the audio pump connects it: control, then data.
    #[test]
    fn a_transport_only_receiver_is_given_its_audio_over_udp() {
        let offered: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let (port, server) = transport_only_receiver(Arc::clone(&offered));
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        let mut spelling = SetupSpelling::Rtsp;
        let local = std::net::UdpSocket::bind("0.0.0.0:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let ((receiver_control, receiver_data), rtcp) =
            setup_audio_transport(&mut control, &mut spelling, None, local)
                .expect("the transport form of the audio SETUP");
        assert_eq!(
            (receiver_control, receiver_data),
            (6010, 6009),
            "the answer's data port is the one it spelled, and the control half \
             is the next port up, as RAOP pairs them"
        );
        let sent = offered
            .lock()
            .unwrap()
            .clone()
            .expect("the request offered a transport");
        assert_eq!(
            crate::airplay::control::transport_port(&sent, "client_port"),
            Some(local),
            "the retransmission port the transport promises is the socket the \
             caller opened: {sent}"
        );
        let promised = sent
            .split("client_port=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .and_then(|pair| pair.split(';').next())
            .and_then(|pair| pair.split('-').nth(1))
            .and_then(|half| half.parse::<u16>().ok())
            .expect("the transport names a port pair");
        assert_eq!(
            promised,
            rtcp.local_addr().unwrap().port(),
            "and the second half is a socket this sender holds open for the \
             life of the session"
        );
        drop(control);
        let _ = server.join();
    }
}
