//! The AirPlay 2 mirroring session: what happens between FairPlay SAP and the
//! first frame.
//!
//! The order is fixed and a receiver that is missing any step either ignores
//! the next request or answers 401:
//!
//! ```text
//! SETUP (control)   sessionUUID, PTP timing, peer list        → timing/event ports
//! RECORD            Session, Range, RTP-Info                  → 200
//! SETPEERS          [receiver address, sender address]        → 200
//! SETUP (stream 96) screen audio: ct/spf/sr/shk/our ports     → its ports
//! SETUP (stream 110) streams[0]: shk/shiv/latencyMs/...       → dataPort
//! ```
//!
//! macOS puts an HTTP Digest gate in front of every one of those when the
//! receiver has a password. Digest needs a nonce, the nonce arrives with a 401,
//! and a 401 on this connection makes the receiver stop answering — so the
//! first attempt is a probe: learn the nonce, drop the connection, run the
//! whole handshake again with the `Authorization` header already attached.
//!
//! The mirror key is not a FairPlay output: it is
//! `HKDF-SHA512(shared secret, "DataStream-Salt<stream id>",
//! "DataStream-Output-Encryption-Key")`, and every frame is sealed with
//! ChaCha20-Poly1305 using the 128-byte header as AAD.

use anyhow::{bail, Context, Result};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Instant;
use rand::RngCore;

use crate::airplay::control::{Control, Response, READ_TIMEOUT, SESSION_READ_TIMEOUT};
use crate::airplay::ntp::NtpTiming;
use crate::airplay::plist::Plist;
use crate::airplay::ptp::{
    clock_id_from_device_id, ntp_epoch_ms, random_device_id, MediaClock, PtpMaster,
};
use crate::airplay::NEEDS_PAIRING;

const CONTROL_SOURCE_VERSION: &str = "980.71.1";
const CONTROL_MODEL: &str = "Windows";
const CONTROL_NAME: &str = "AeroSend";

/// The screen-audio stream's clock, frame size and announced lead.
///
/// The lead is the one field a shallow sender cannot guess: at 100 ms real
/// receivers keep the UDP traffic alive and never release a sample, and 250 ms
/// is the value a hardware-verified sender uses.
const AUDIO_SAMPLE_RATE: i64 = 44_100;
const AUDIO_SAMPLES_PER_FRAME: i64 = 352;
const AUDIO_LATENCY_MS: i64 = 250;

/// The Digest challenge a receiver puts in front of the session requests.
#[derive(Debug, Clone)]
pub struct DigestChallenge {
    pub realm: String,
    pub nonce: String,
}

impl DigestChallenge {
    /// Reads a `WWW-Authenticate: Digest …` header.
    pub fn parse(response: &Response) -> Option<Self> {
        let header = response.header("WWW-Authenticate")?;
        let rest = header.strip_prefix("Digest ")?;
        let mut realm = "airplay".to_string();
        let mut nonce = None;
        for part in rest.split(',') {
            let part = part.trim();
            if let Some(value) = part.strip_prefix("realm=") {
                realm = value.trim_matches('"').to_string();
            } else if let Some(value) = part.strip_prefix("nonce=") {
                nonce = Some(value.trim_matches('"').to_string());
            }
        }
        Some(Self {
            realm,
            nonce: nonce?,
        })
    }

    /// RFC 2069-style response, which is what these receivers ask for (the
    /// challenge carries no `qop`).
    pub fn authorization(&self, method: &str, uri: &str, password: &str) -> String {
        let ha1 = md5_hex(&format!("AirPlay:{}:{password}", self.realm));
        let ha2 = md5_hex(&format!("{method}:{uri}"));
        let response = md5_hex(&format!("{ha1}:{}:{ha2}", self.nonce));
        format!(
            "Digest username=\"AirPlay\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", \
             response=\"{response}\", algorithm=MD5",
            self.realm, self.nonce
        )
    }
}

/// Which presentation clock the session runs on.
///
/// PTP makes this machine the timing authority: the control SETUP names a peer
/// list, [`crate::airplay::ptp`] announces the clock, and every frame carries
/// that clock identity as its timeline. NTP keeps the receiver's own clock and a
/// plain timing port; it is the path for receivers that never answer the video
/// SETUP under PTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    Ptp,
    Ntp,
}

impl Timing {
    pub fn from_env() -> Self {
        match std::env::var("AEROSEND_AP2_TIMING")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "ntp" => Timing::Ntp,
            _ => Timing::Ptp,
        }
    }
}

/// The screen-audio stream an AirPlay 2 session agreed to.
///
/// The two sockets are the ones whose ports the SETUP advertised, so they are
/// also the only sockets the pump may write from: a receiver that sees the
/// stream arriving from a port it never named drops it silently.
#[derive(Debug)]
pub struct AudioStream {
    /// Our socket for the periodic RTP↔clock announces.
    pub control: std::net::UdpSocket,
    /// Our socket the audio packets go out of.
    pub data: std::net::UdpSocket,
    /// The receiver's `(control, data)` ports, from its stream 96 reply.
    pub receiver: (u16, u16),
    /// The RTP position RECORD declared; the stream starts at exactly this pair.
    pub start: (u16, u32),
    /// The stream connection id the SETUP named, which an NTP-clocked receiver
    /// wants to see as the packet's SSRC.
    pub stream_id: u64,
    /// The timing protocol the session runs on. It decides the shape of the
    /// announce packet and how often it has to be repeated.
    pub timing: Timing,
    /// The ChaCha20-Poly1305 key: the first 32 bytes of the pairing secret, the
    /// same bytes the SETUP put in `shk`.
    pub key: [u8; 32],
    /// How deep the receiver's audio lead has to be, in samples of the 44.1 kHz
    /// clock — the value the SETUP put in `latencyMin`, and the amount the
    /// announce subtracts when it names the position being rendered.
    pub latency_samples: u32,
}

/// A negotiated AirPlay 2 mirroring session, short of the data socket.
#[derive(Debug)]
pub struct Session {
    pub stream_id: u64,
    pub data_port: u16,
    /// ChaCha20-Poly1305 key for the mirror socket.
    pub video_key: [u8; 32],
    /// The control URI the RECORD and SETPEERS were sent to.
    pub uri: String,
    pub session_uuid: String,
    /// The clock identity every frame header carries as its timeline. On a PTP
    /// session this is *our* grandmaster id, because our timing packets are
    /// what the receiver locked to; on a receiver-clocked session it is the
    /// receiver's own id.
    pub timeline_id: u64,
    /// The presentation clock, shared with the mirror writer so a frame stamp
    /// and a Follow_Up timestamp describe the same instant.
    pub media: Arc<MediaClock>,
    /// The screen-audio stream, when the caller asked for audio and the
    /// receiver answered the stream 96 SETUP with ports of its own.
    pub audio: Option<AudioStream>,
    /// The event channel, when the receiver named one. Kept open for the life
    /// of the session: receivers that publish events stop answering when it is
    /// missing, and some will not start rendering until it is connected.
    pub event: Option<TcpStream>,
    /// The receiver's screen as it names it in the control SETUP reply or its
    /// post-SETUP `/info`: the sender must not encode above this or the
    /// receiver has nothing it can decode.
    pub display: Option<crate::airplay::handshake::Display>,
    /// The gPTP grandmaster this session promised. It stops when the session
    /// drops.
    #[allow(dead_code)]
    pub ptp: Option<crate::airplay::ptp::PtpMaster>,
    /// The timing port this session promised under NTP. It stops when the
    /// session drops.
    #[allow(dead_code)]
    pub ntp: Option<NtpTiming>,
}

/// Everything the session needs that the caller already knows.
pub struct Request<'a> {
    pub host: &'a str,
    pub port: u16,
    pub shared_secret: &'a [u8],
    /// Attached to every request when the receiver answered a probe with 401.
    pub digest: Option<DigestChallenge>,
    pub password: Option<&'a str>,
    /// The two keys the encrypted control channel uses; the stream descriptor
    /// carries their first 16 bytes as `shk`/`shiv`.
    pub write_key: &'a [u8; 32],
    pub read_key: &'a [u8; 32],
    pub timing: Timing,
    /// Ask for the screen-audio stream (type 96) as well as the picture.
    pub audio: bool,
}

/// Runs the four session requests and returns the stream key and port.
///
/// `probe` is the first control SETUP without credentials. Callers use it to
/// learn whether a digest gate exists before paying for a second handshake.
pub fn negotiate(control: &mut Control, request: &Request<'_>) -> Result<Session> {
    let session_uuid = uuid4_upper();
    let stream_id = rand::random::<u64>() >> 4;
    let uri = format!("rtsp://{}:{}/{}", request.host, request.port, stream_id);
    let password = request.password.unwrap_or_default();
    let device_id = random_device_id();
    let sender_clock_id = clock_id_from_device_id(&device_id);

    // The timing transports are started before the protocol is named, because
    // naming one is the promise the operating system can refuse: a receiver told
    // PTP locks its presentation clock to our grandmaster and waits for Sync
    // packets, and a receiver told NTP sends its timing queries to the port we
    // advertise. With nothing behind either promise the session negotiates, the
    // data port takes frames, and the screen stays black — so the SETUP names the
    // protocol the machine can actually keep, and only ever names a port that
    // answers.
    let media = Arc::new(MediaClock::new());
    let ptp = if request.timing == Timing::Ptp {
        start_grandmaster(control, request.host, sender_clock_id, &media)
    } else {
        None
    };
    let ntp = match &ptp {
        Some(_) => None,
        None => start_timing_port(control),
    };
    let timing = if ptp.is_some() {
        request.timing
    } else {
        Timing::Ntp
    };
    let timing_port = ntp.as_ref().map(NtpTiming::port);

    // Control SETUP. The receiver answers the video SETUP once the session names
    // a clock it can follow — ours when the grandmaster is live, its own under
    // NTP.
    let setup_started = Instant::now();
    // This is the request a receiver *decides*, and an iMac measured here sat on
    // it for 15 s before answering. The ordinary LAN deadline turns that answer
    // into a dead socket, so the session SETUP gets the patient one and everything
    // after it goes back to answering at wire speed.
    control.read_deadline(SESSION_READ_TIMEOUT)?;
    let setup = control_setup(
        control,
        request,
        &session_uuid,
        &uri,
        &device_id,
        timing,
        timing_port,
    );
    control.read_deadline(READ_TIMEOUT)?;
    let response = setup?;
    tracing::info!(
        "control SETUP answered {} {} in {:.0} ms",
        response.status,
        response.reason,
        setup_started.elapsed().as_secs_f64() * 1000.0
    );
    if response.status == 401 && request.digest.is_none() {
        // The receiver wants the AirPlay password on every session request, and
        // the only place that password is known is the pairing the user did.
        bail!(
            "{NEEDS_PAIRING} 接收端要求密码认证：请重新配对一次，配对时输入的密码会被保存，             之后投屏自动使用。"
        );
    }
    if !(200..300).contains(&response.status) {
        // The refusal body is the only thing that names which part of the SETUP
        // the receiver rejected; without it a 400 is a guess.
        tracing::warn!(
            "control SETUP refused with {} {}; receiver replied {:?}",
            response.status,
            response.reason,
            Plist::parse(&response.body).unwrap_or(Plist::Data(response.body.clone())),
        );
    }
    response.ok("control SETUP")?;
    // A receiver that answers with no plist is refusing the session in a way we
    // cannot read; treating an unparsable reply as "no clock named" keeps the
    // session running on the sender's own clock.
    let setup_reply = response.plist("control SETUP").ok();
    let mut display = setup_reply.as_ref().and_then(|reply| {
        reply
            .get("info")
            .and_then(crate::airplay::handshake::read_display)
            .or_else(|| crate::airplay::handshake::read_display(reply))
    });
    if display.is_none() {
        // macOS names its screens in the encrypted /info the sender can read
        // only after the session exists, not in the unauthenticated advert.
        let headers = [
            ("Accept", "application/x-apple-binary-plist".to_string()),
            ("User-Agent", "AirPlay/320.20".to_string()),
        ];
        if let Ok(info) = control.http("GET", "/info", &headers, &[]) {
            if let Ok(plist) = info.plist("GET /info") {
                display = crate::airplay::handshake::read_display(&plist);
            }
        }
    }
    if let Some(display) = display {
        let (dw, dh, dfps) = (display.width, display.height, display.max_fps);
        tracing::info!(
            "receiver display: {dw}x{dh} at up to {dfps}fps (from the session)"
        );
    }
    let received = parse_u64(response.header("X-Apple-RequestReceivedTimestamp"));
    let processing = parse_u64(response.header("X-Apple-ProcessingTime"));
    // The header names the instant the SETUP landed on the receiver's clock,
    // whichever timing protocol was negotiated: a frame stamped from anywhere
    // else is scheduled in the wrong place, which is a black screen. An NTP
    // session with no header reads its stamps as wall-clock NTP, so the sender's
    // own NTP clock anchors it; a PTP session with neither has no timeline to
    // name and the caller's stamp stands in.
    let anchor_ms = if received > 0 {
        received + processing
    } else if timing == Timing::Ntp {
        ntp_epoch_ms()
    } else {
        0
    };
    media.set_anchor(anchor_ms);
    tracing::info!(
        "session clock: {timing:?}, anchored at {anchor_ms} ms \
         (receiver header {received} + processing {processing})"
    );
    // With a live grandmaster we are the timing master, so the clock identity in
    // every frame header is our own — the same one the Announce and Follow_Up
    // packets carry. An NTP session names no clock at all.
    let timeline_id = if ptp.is_some() { sender_clock_id } else { 0 };
    let event = setup_reply
        .as_ref()
        .and_then(|reply| reply.get("eventPort"))
        .and_then(Plist::as_i64)
        .filter(|port| *port > 0 && *port < 65536)
        .and_then(|port| {
            let address = format!("{}:{}", request.host, port);
            match TcpStream::connect(&address) {
                Ok(socket) => {
                    socket.set_nodelay(true).ok();
                    Some(socket)
                }
                Err(error) => {
                    tracing::warn!("the receiver's event channel at {address} refused: {error}");
                    None
                }
            }
        });

    // RECORD. The RTP position it declares is the position the screen-audio
    // stream has to start at: a sender that announces one pair here and puts
    // another on the wire leaves the receiver waiting for packets it will never
    // see, so the same two numbers go to the audio pump.
    let audio_start = (rand::random::<u16>(), rand::random::<u32>());
    let headers = [
        ("Session", session_uuid.clone()),
        ("Range", "npt=0-".to_string()),
        (
            "RTP-Info",
            format!("seq={};rtptime={}", audio_start.0, audio_start.1),
        ),
    ];
    let response = rtsp_request(
        control,
        "RECORD",
        &uri,
        &[],
        &headers,
        request.digest.as_ref(),
        password,
    )?;
    response.ok("RECORD")?;

    // SETPEERS is part of the PTP path only; the NTP session has no peer list.
    if timing == Timing::Ptp {
        let peers = Plist::Array(vec![
            Plist::String(request.host.to_string()),
            Plist::String(local_ip(control)),
        ])
        .to_bytes();
        let response = rtsp_request(
            control,
            "SETPEERS",
            &uri,
            &peers,
            &[],
            request.digest.as_ref(),
            password,
        )?;
        // Some receivers do not implement SETPEERS; the stream can still work.
        if !(200..300).contains(&response.status) {
            tracing::debug!("SETPEERS answered {}", response.status);
        }
    }

    // Silent screen audio. The receiver expects stream 96 on the control
    // session before the video stream; a session that only names a picture
    // stream never starts rendering.
    let audio = if request.audio {
        setup_audio(control, request, &uri, stream_id, audio_start, timing)
    } else {
        None
    };

    // Video stream 110.
    let write_key = request.write_key;
    let read_key = request.read_key;
    let video_id = rand::random::<u64>() >> 4;
    let video_uri = format!("rtsp://{}:{}/{}", request.host, request.port, video_id);
    let stream = Plist::dict()
        .set("type", 110i64)
        .set("streamConnectionID", video_id as i64)
        .set("latencyMs", 75i64)
        .set(
            "timestampInfo",
            Plist::Array(vec![
                Plist::dict().set("name", "SubSu".to_string()),
                Plist::dict().set("name", "BePxT".to_string()),
                Plist::dict().set("name", "AfPxT".to_string()),
                Plist::dict().set("name", "BefEn".to_string()),
                Plist::dict().set("name", "EmEnc".to_string()),
            ]),
        )
        .set("shk", write_key[..16].to_vec())
        .set("shiv", read_key[..16].to_vec());
    let body = Plist::dict()
        .set("streams", Plist::Array(vec![stream]))
        .to_bytes();
    let response = rtsp_request(
        control,
        "SETUP",
        &video_uri,
        &body,
        &[],
        request.digest.as_ref(),
        password,
    )?;
    response.ok("video SETUP")?;
    let reply = response.plist("video SETUP")?;
    let data_port = reply
        .get("streams")
        .and_then(Plist::as_array)
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream.get("type").and_then(Plist::as_i64) == Some(110))
        })
        .and_then(|stream| stream.get("dataPort"))
        .and_then(Plist::as_i64)
        .map(|port| (port as u64 & 0xFFFF) as u16)
        .filter(|port| *port > 0)
        .context("the video SETUP reply carries no dataPort")?;

    let video_key = data_stream_key(request.shared_secret, video_id);

    Ok(Session {
        stream_id: video_id,
        data_port,
        video_key,
        uri,
        session_uuid,
        timeline_id,
        media,
        audio,
        event,
        display,
        ptp,
        ntp,
    })
}

/// Asks for the screen-audio stream and hands back what the pump needs.
///
/// A refusal costs the user the sound, not the picture: the session keeps
/// running on video alone, and the receiver's own answer is what goes in the
/// log — it is the only thing that says which field it objected to.
fn setup_audio(
    control: &mut Control,
    request: &Request<'_>,
    uri: &str,
    stream_id: u64,
    start: (u16, u32),
    timing: Timing,
) -> Option<AudioStream> {
    let control_socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    let data_socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    let control_port = control_socket.local_addr().ok()?.port();
    let data_port = data_socket.local_addr().ok()?.port();

    // The audio key is the pairing secret itself, not a per-session random: the
    // receiver derives the same bytes from the pair-verify it just completed,
    // and `shk` is where it is told which ones to use. A secret that short is a
    // broken handshake, and a stream the receiver cannot open is worse than no
    // stream at all, so this refuses rather than pads.
    let Some(key) = request.shared_secret.get(..32) else {
        tracing::warn!(
            "the pairing secret is {} bytes; stream 96 is sealed with 32",
            request.shared_secret.len()
        );
        return None;
    };
    let key: [u8; 32] = key.try_into().expect("32 bytes");
    let stream = Plist::dict()
        .set("type", 96i64)
        .set("streamConnectionID", stream_id as i64)
        // ALAC frames of `spf` samples — the payload the pump seals and sends.
        .set("ct", 2i64)
        .set("spf", AUDIO_SAMPLES_PER_FRAME)
        .set("sr", AUDIO_SAMPLE_RATE)
        .set("audioFormat", 0x40000i64)
        .set("audioMode", "default".to_string())
        .set("usingScreen", true)
        .set("latencyMin", AUDIO_SAMPLE_RATE * AUDIO_LATENCY_MS / 1000)
        .set("latencyMax", AUDIO_SAMPLE_RATE * 2)
        .set("controlPort", control_port as i64)
        .set("dataPort", data_port as i64)
        .set("shk", key.to_vec())
        .set("isMedia", true)
        .set("supportsDynamicStreamID", false);
    let body = Plist::dict()
        .set("streams", Plist::Array(vec![stream]))
        .to_bytes();
    let response = rtsp_request(
        control,
        "SETUP",
        uri,
        &body,
        &[],
        request.digest.as_ref(),
        request.password.unwrap_or_default(),
    )
    .ok()?;
    if !(200..300).contains(&response.status) {
        tracing::warn!(
            "screen-audio SETUP refused with {} {}; receiver replied {:?}",
            response.status,
            response.reason,
            Plist::parse(&response.body).unwrap_or(Plist::Data(response.body.clone())),
        );
        return None;
    }
    let reply = response.plist("screen-audio SETUP").ok();
    let stream = reply
        .as_ref()
        .and_then(|reply| reply.get("streams"))
        .and_then(Plist::as_array)
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream.get("type").and_then(Plist::as_i64) == Some(96))
        });
    // A receiver that writes its port as a signed 16-bit value hands back the
    // two's complement of it, so the low 16 bits are the port and nothing else.
    let port = |name: &str| -> Option<u16> {
        stream?
            .get(name)
            .and_then(Plist::as_i64)
            .map(|raw| (raw as u64 & 0xFFFF) as u16)
            .filter(|raw| *raw > 0)
    };
    let remote_data = port("dataPort");
    // A receiver that names only one socket gets the same port for the announces.
    let remote_control = port("controlPort").or(remote_data);
    match (remote_control, remote_data) {
        (Some(remote_control), Some(remote_data)) => {
            tracing::info!(
                "screen-audio SETUP answered {} {}: receiver ports ({remote_control}, {remote_data}), \
                 our ports ({control_port}, {data_port})",
                response.status,
                response.reason
            );
            Some(AudioStream {
                control: control_socket,
                data: data_socket,
                receiver: (remote_control, remote_data),
                start,
                stream_id,
                latency_samples: (AUDIO_SAMPLE_RATE * AUDIO_LATENCY_MS / 1000) as u32,
                timing,
                key,
            })
        }
        _ => {
            tracing::warn!(
                "the receiver took the screen-audio SETUP but named no type-96 ports; \
                 mirroring video only"
            );
            None
        }
    }
}

/// Binds the timing ports and starts announcing, or reports that this machine
/// could not be the grandmaster.
///
/// A receiver can hold the ports itself, and a second AeroSend on the same box
/// will already have them; neither is worth failing a session over.
pub(crate) fn start_grandmaster(
    control: &Control,
    host: &str,
    clock_id: u64,
    media: &Arc<MediaClock>,
) -> Option<PtpMaster> {
    let local = local_ipv4(control)?;
    let remote: std::net::Ipv4Addr = match host.parse() {
        Ok(address) => address,
        Err(_) => return None,
    };
    match PtpMaster::start(local, remote, clock_id, media.clone()) {
        Ok(master) => Some(master),
        Err(error) => {
            tracing::warn!("{error:#} — the session runs on the receiver's clock");
            None
        }
    }
}

/// Opens the NTP timing port, or reports that this machine has no UDP port to
/// promise. A session with neither transport is the one case where the SETUP
/// names NTP without a port: the receiver falls back to the timestamp in the
/// frames and its own clock, which is what a sender that cannot answer queries
/// should ask for.
fn start_timing_port(control: &Control) -> Option<NtpTiming> {
    let local = local_ipv4(control)?;
    match NtpTiming::start(local) {
        Ok(timing) => Some(timing),
        Err(error) => {
            tracing::warn!("{error:#} — the session names no timing port");
            None
        }
    }
}

/// The address the control connection actually leaves on, which is the one the
/// receiver can reach for timing.
fn local_ipv4(control: &Control) -> Option<std::net::Ipv4Addr> {
    match local_ip(control).parse() {
        Ok(address) => Some(address),
        Err(_) => {
            tracing::warn!("the control connection is not on an IPv4 address; no timing transport");
            None
        }
    }
}

fn parse_u64(value: Option<&str>) -> u64 {
    value
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Sends the control SETUP. The digest is whatever the caller already has:
/// `None` on the first attempt, the challenge from a probe otherwise.
///
/// The caller owns the read deadline: this is the request a receiver may sit on
/// for seconds, and only the request that opens a session is worth waiting for.
///
/// `timing` is the protocol the sender can actually keep for the life of the
/// session, not what it would prefer: the peer list names a clock the receiver
/// has to be given packets for, so it travels with PTP and nothing else, and
/// `timing_port` is only ever the port of a live responder.
#[allow(clippy::too_many_arguments)]
fn control_setup(
    control: &mut Control,
    request: &Request<'_>,
    session_uuid: &str,
    uri: &str,
    device_id: &str,
    timing: Timing,
    timing_port: Option<u16>,
) -> Result<Response> {
    let mut body = Plist::dict()
        .set("deviceID", device_id.to_string())
        .set("macAddress", device_id.to_string())
        .set("sessionUUID", session_uuid.to_string())
        .set("sourceVersion", CONTROL_SOURCE_VERSION.to_string())
        .set("isScreenMirroringSession", true)
        .set("osBuildVersion", "13F69".to_string())
        .set("model", CONTROL_MODEL.to_string())
        .set("name", CONTROL_NAME.to_string())
        .set("updateSessionRequest", false)
        .set("combinedGetInfoWithControlSetup", true);
    match timing {
        Timing::Ptp => {
            let clock_id = clock_id_from_device_id(device_id);
            let peer = Plist::dict()
                .set("ID", uuid4_upper())
                .set("SupportsClockPortMatchingOverride", true)
                .set("DeviceType", 0i64)
                .set("Addresses", Plist::Array(vec![Plist::String(local_ip(control))]))
                .set("ClockID", clock_id as i64);
            body = body
                .set("timingProtocol", "PTP".to_string())
                .set("timingPeerInfo", peer.clone())
                .set("timingPeerList", Plist::Array(vec![peer]));
        }
        Timing::Ntp => {
            body = body.set("timingProtocol", "NTP".to_string());
            if let Some(port) = timing_port {
                body = body.set("timingPort", port as i64);
            }
        }
    }
    let body = body.to_bytes();
    rtsp_request(
        control,
        "SETUP",
        uri,
        &body,
        &[],
        request.digest.as_ref(),
        request.password.unwrap_or_default(),
    )
}

/// One unauthenticated control SETUP, to learn whether the receiver gates the
/// session with Digest. A 401 hands back the challenge; a 2xx means there is no
/// gate (and the caller should not pay for a second handshake).
pub fn probe(control: &mut Control, request: &Request<'_>) -> Result<Option<DigestChallenge>> {
    let session_uuid = uuid4_upper();
    let device_id = random_device_id();
    let uri = format!(
        "rtsp://{}:{}/{}",
        request.host,
        request.port,
        rand::random::<u64>() >> 4
    );
    // The probe owns no session and answers nothing, so it names no transport:
    // NTP with no port is the one SETUP that promises the receiver nothing.
    let response = control_setup(
        control,
        request,
        &session_uuid,
        &uri,
        &device_id,
        Timing::Ntp,
        None,
    )?;
    if response.status == 401 {
        return DigestChallenge::parse(&response)
            .map(Some)
            .context("the receiver asked for Digest without a nonce");
    }
    if !(200..300).contains(&response.status) {
        // The probe only answers the question "is there a password gate". A
        // receiver that refuses it — a cold macOS mirror answers this very
        // request with 400 after fifteen seconds — has said nothing about the
        // session the caller is about to open, so the refusal is logged and the
        // caller proceeds without credentials rather than failing here.
        tracing::debug!(
            "the digest probe was refused with {} {}; continuing without a challenge",
            response.status,
            response.reason
        );
    }
    Ok(None)
}

fn rtsp_request(
    control: &mut Control,
    method: &str,
    uri: &str,
    body: &[u8],
    extra: &[(&str, String)],
    challenge: Option<&DigestChallenge>,
    password: &str,
) -> Result<Response> {
    let mut headers: Vec<(&str, String)> = vec![
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("X-Apple-ProtocolVersion", "1".to_string()),
    ];
    headers.extend(extra.iter().cloned());
    if let Some(challenge) = challenge {
        headers.push((
            "Authorization",
            challenge.authorization(method, uri, password),
        ));
    }
    control.rtsp(method, uri, &headers, body)
}

/// A local IPv4 address, used in the SETUP and SETPEERS payloads.
fn local_ip(control: &Control) -> String {
    control
        .local_addr_ip()
        .unwrap_or_else(|| "0.0.0.0".to_string())
}

/// `HKDF-SHA512(shared, salt = "DataStream-Salt<id>", info = "DataStream-Output-Encryption-Key")`.
pub fn data_stream_key(shared: &[u8], stream_id: u64) -> [u8; 32] {
    let salt = format!("DataStream-Salt{stream_id}");
    crate::airplay::kdf::hkdf_sha512(
        salt.as_bytes(),
        shared,
        b"DataStream-Output-Encryption-Key",
        32,
    )
    .try_into()
    .expect("32 bytes")
}

fn uuid4_upper() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
    .to_uppercase()
}

fn md5_hex(text: &str) -> String {
    let digest = md5_digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A small MD5: the Digest response needs it and the crate does not already
/// depend on a hash that provides it. Only correctness matters here — the
/// value travels inside a header, not as a secret of our own.
fn md5_digest(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
        5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6,
        10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut message = input.to_vec();
    let bits = (input.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_le_bytes());

    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in message.chunks(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = a
                .wrapping_add(f)
                .wrapping_add(K[i])
                .wrapping_add(m[g])
                .rotate_left(S[i])
                .wrapping_add(b);
            a = d;
            d = c;
            c = b;
            b = next;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_the_known_vectors() {
        let hex = |bytes: [u8; 16]| {
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(hex(md5_digest(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5_digest(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5_digest(b"The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }

    #[test]
    fn a_digest_header_is_computed_without_qop() {
        let challenge = DigestChallenge {
            realm: "airplay".to_string(),
            nonce: "abc".to_string(),
        };
        let header = challenge.authorization("SETUP", "rtsp://host/1", "9966");
        assert!(header.starts_with("Digest username=\"AirPlay\""));
        assert!(header.contains("nonce=\"abc\""));
        assert!(header.contains("algorithm=MD5"));
        // Same inputs, same token; a different password changes it.
        assert_eq!(header, challenge.authorization("SETUP", "rtsp://host/1", "9966"));
        assert_ne!(header, challenge.authorization("SETUP", "rtsp://host/1", "0000"));
    }

    #[test]
    fn the_clock_id_is_the_device_id_in_eui_64_form() {
        assert_eq!(
            clock_id_from_device_id("AA:BB:CC:DD:EE:FF"),
            u64::from_be_bytes([0xA8, 0xBB, 0xCC, 0xFF, 0xFE, 0xDD, 0xEE, 0xFF])
        );
    }
}
