//! The AirPlay mirroring channel: 128-byte headers and one AES-128-CTR
//! keystream over a single TCP connection.
//!
//! This is not RTP. The receiver names a TCP port in its reply to the stream
//! 110 `SETUP`, and every frame after that is a header followed by a payload:
//!
//! ```text
//! 128-byte header | payload
//! ```
//!
//! The header is little-endian, unlike most of AirPlay:
//!
//! | offset | type | meaning |
//! |---|---|---|
//! | 0 | u32 | payload length |
//! | 4 | u16 | payload type: 0 video, 1 codec config, 2 heartbeat. Bit 12 of
//! |   |     | the high byte marks an IDR, so a key frame reads `0x1000` |
//! | 6 | u16 | option: `0x0116` on a codec config, `0x001e` on a heartbeat |
//! | 8 | u64 | media timestamp |
//! | 16, 20 | f32 | encoded width, height (codec config only) |
//! | 40 | u64 | timeline clock identity (video only) |
//! | 40, 44 | f32 | source width, height (codec config only) |
//! | 56, 60 | f32 | output width, height (codec config only) |
//!
//! Video payloads are AVCC — 4-byte big-endian lengths followed by NAL units —
//! encrypted with the keystream from [`stream_keys`], unless the operator pins
//! `AEROSEND_MIRROR_ANNEXB` and they keep the encoder's start codes instead. The
//! keystream runs across
//! frame boundaries, so one [`MirrorWriter`] owns one cipher for the life of the
//! connection and a frame cannot be encrypted on its own. The header and a
//! codec config's payload travel in the clear.
//!
//! Both dialects pair a parameter set with the picture that follows it by their
//! timestamps: a receiver that reads the config and then a key frame carrying a
//! different stamp treats the config as stale, discards it and never starts its
//! decoder. That is why [`MirrorWriter::write_codec_config`] records the stamp it
//! used and [`MirrorWriter::write_video`] repeats it on the next frame.

use anyhow::{Context, Result};
use sha2::{Digest, Sha512};
use std::io::Write;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::airplay::aes::AesCtr;
use crate::airplay::h264::Nal;

pub const PAYLOAD_VIDEO: u16 = 0;
/// An IDR picture: the type field is video, with the key-frame bit in the byte
/// above it (`packet[4] = 0x00, packet[5] = 0x10`).
pub const PAYLOAD_IDR: u16 = 0x1000;
pub const PAYLOAD_CODEC: u16 = 1;
/// The option every AirPlay receiver puts on an h264 parameter-set packet.
const OPTION_CODEC: u16 = 0x0116;
const HEADER_LENGTH: usize = 128;

/// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;

/// The mirroring stream cipher:
///
/// ```text
/// eaes = SHA-512(aesKey ‖ shared)        // when a secret is handed over
/// key  = SHA-512("AirPlayStreamKey" ‖ connectionID ‖ eaes[0..16])[0..16]
/// iv   = SHA-512("AirPlayStreamIV"  ‖ connectionID ‖ eaes[0..16])[0..16]
/// ```
///
/// `connectionID` is the decimal `streamConnectionID` the sender put in its own
/// SETUP plist, not a binary blob.
///
/// An empty `ecdh_shared` skips the first stage and seals with the FairPlay key
/// as it stands. Which of the two a receiver computes is not something its
/// answers say out loud, so it is settled on screens: 当贝投屏I7 mirrored normally
/// under a session that never paired and hashed the key with a buffer of
/// thirty-two zeros, which is what an unauthenticated session sends. The empty
/// shape stays reachable through `AEROSEND_AP1_NO_ECDH_HASH=1`, because a second
/// receiver may zero it differently — the two derivations are different
/// keystreams, and picking wrong is a black screen rather than an error.
pub fn stream_keys(
    aes_key: &[u8],
    ecdh_shared: &[u8],
    connection_id: &str,
) -> Result<([u8; 16], [u8; 16])> {
    if aes_key.len() != 16 {
        anyhow::bail!("mirror aes key is {} bytes, want 16", aes_key.len());
    }
    if !(ecdh_shared.is_empty() || ecdh_shared.len() == 32) {
        anyhow::bail!(
            "mirror shared secret is {} bytes, want 32 or none",
            ecdh_shared.len()
        );
    }
    let seed = if ecdh_shared.is_empty() {
        aes_key.to_vec()
    } else {
        let mut hasher = Sha512::new();
        hasher.update(aes_key);
        hasher.update(ecdh_shared);
        hasher.finalize()[..16].to_vec()
    };
    Ok((
        labelled_key("AirPlayStreamKey", connection_id, &seed),
        labelled_key("AirPlayStreamIV", connection_id, &seed),
    ))
}

fn labelled_key(label: &str, connection_id: &str, eaes: &[u8]) -> [u8; 16] {
    let mut hasher = Sha512::new();
    hasher.update(label.as_bytes());
    hasher.update(connection_id.as_bytes());
    hasher.update(&eaes[..16]);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// The sender's wall clock as an NTP timestamp: the high half counts seconds
/// since 1900, the low half is the binary fraction of the current second.
///
/// A receiver that measures latency compares this against its own clock, so the
/// field has to be a wall clock rather than a per-session counter.
pub fn ntp_now() -> u64 {
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = since_unix.as_secs() + NTP_EPOCH_OFFSET;
    let micros = since_unix.subsec_micros() as u64;
    (seconds << 32) | ((micros << 32) / 1_000_000)
}

/// One frame header, ready to write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameHeader {
    pub size: u32,
    pub payload_type: u16,
    pub option: u16,
    pub ntp: u64,
    /// The picture size the encoder produces, only meaningful on a codec config:
    /// what the receiver sizes its decoder for.
    pub encoded: (u32, u32),
    /// Source geometry, only meaningful on a codec config.
    pub source: (u32, u32),
    /// Output geometry the sender will actually deliver.
    pub output: (u32, u32),
}

impl FrameHeader {
    pub fn to_bytes(&self) -> [u8; HEADER_LENGTH] {
        let mut bytes = [0u8; HEADER_LENGTH];
        bytes[0..4].copy_from_slice(&self.size.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.payload_type.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.option.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.ntp.to_le_bytes());
        // The geometry fields are floats even though they count pixels; the
        // reader turns them back into integers and treats a non-positive or
        // non-finite value as absent. A video packet leaves all of them zero:
        // there, offset 40 holds the timeline id instead.
        for (at, value) in [
            (16, self.encoded.0),
            (20, self.encoded.1),
            (40, self.source.0),
            (44, self.source.1),
            (56, self.output.0),
            (60, self.output.1),
        ] {
            bytes[at..at + 4].copy_from_slice(&(value as f32).to_le_bytes());
        }
        bytes
    }

    /// Parses a header the same way the receiver does, so a round trip proves
    /// the writer put each field at the offset the reader asks for.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_LENGTH {
            anyhow::bail!("mirror header is {} bytes", bytes.len());
        }
        let real = |at: usize| {
            let value = f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            if value.is_finite() && value > 0.0 {
                value as u32
            } else {
                0
            }
        };
        Ok(Self {
            size: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            payload_type: u16::from_le_bytes(bytes[4..6].try_into().unwrap()) & 0xff,
            option: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            ntp: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            encoded: (real(16), real(20)),
            source: (real(40), real(44)),
            output: (real(56), real(60)),
        })
    }
}

/// Four zero bytes then the frame counter, little-endian — the nonce AirPlay 2
/// uses for every frame of the mirror stream.
fn chacha_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// The codec-config payload: an AVCC `decoderConfig` carrying one SPS and one
/// PPS. Receivers read the parameter set lengths from this and rebuild Annex-B.
pub fn codec_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    // [configuration version, profile, compatibility, level, length size, pps
    // count] — the profile and level are read out of the SPS header so a
    // receiver can choose a decoder before it has seen a single slice. The
    // length-size byte carries six reserved bits that the spec fixes to 1
    // (Apple's own captures have 0xff there), so it is written as 0xfc|3.
    let header = [
        1u8,
        sps.get(1).copied().unwrap_or(0x42),
        sps.get(2).copied().unwrap_or(0x00),
        sps.get(3).copied().unwrap_or(0x1e),
        0xfc | 3,
        0xe1,
    ];
    out.extend_from_slice(&header);
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

/// Access units in AVCC: a 4-byte big-endian length in front of every NAL unit,
/// which is what the encoder's Annex-B start codes become on the wire.
pub fn avcc(nalus: &[Nal]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in nalus {
        out.extend_from_slice(&(nal.data.len() as u32).to_be_bytes());
        out.extend_from_slice(&nal.data);
    }
    out
}

/// The same pictures with the encoder's own spelling kept: a 4-byte start code in
/// front of every NAL instead of an MP4 length.
///
/// A receiver that hands the payload straight to a decoder expecting in-band
/// parameter sets reads this, and a payload it cannot parse is a black screen
/// with no error and no close — the wire keeps accepting bytes.
pub fn annexb(nalus: &[&Nal]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in nalus {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&nal.data);
    }
    out
}

/// The decoder config in that spelling: the parameter sets themselves, start
/// coded, with no AVCC wrapper around them.
pub fn annexb_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(START_CODE.len() * 2 + sps.len() + pps.len());
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(sps);
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(pps);
    out
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// How much video the connection may hold back because the receiver has not
/// taken it yet.
///
/// This is the sender's whole tolerance for a receiver that stops reading. The
/// alternative — hand the bytes to a blocking socket and wait — is what used to
/// happen, and a stalled receiver turned it into a frozen picture followed by
/// the local stack aborting the connection (`os error 10053`). Two megabytes is
/// a few seconds of video at the default bitrate: enough to ride out a
/// scheduling hiccup, old enough that a picture queued behind it is no longer
/// the screen the sender is looking at.
pub const MAX_QUEUED_BYTES: usize = 2 * 1024 * 1024;

/// Writes encoded pictures to one mirroring connection.
///
/// The socket is never allowed to block this writer. Bytes go into a queue and
/// [`MirrorWriter::pump`] hands the socket as much as it will take; when the
/// queue is full, [`MirrorWriter::write_video`] refuses the picture instead of
/// waiting for the receiver.
/// How the mirror socket is enciphered.
pub enum Cipher {
    /// A receiver with a stubbed FairPlay handshake cannot have a key we could
    /// match; its advertised encryption types can include "none".
    Clear,
    /// AirPlay 1: AES-128-CTR, keystream continuous across the session.
    Aes(AesCtr),
    /// AirPlay 2: ChaCha20-Poly1305 per frame, the 128-byte header as the AAD,
    /// and one counter for the session. The key comes from the pair-verify
    /// secret (`DataStream-Output-Encryption-Key`), not from FairPlay.
    Chacha {
        key: [u8; 32],
        counter: u64,
        /// The clock identity named by the session's timing protocol, written
        /// into every picture header. Zero when the receiver never named one.
        timeline: Option<u64>,
        /// The clock the session's timing packets carry, so a frame stamp and a
        /// Follow_Up timestamp describe the same instant.
        media: Arc<crate::airplay::ptp::MediaClock>,
        /// The last picture's stamp, so two frames inside the same millisecond
        /// still reach the receiver in increasing order.
        last_stamp: Option<u64>,
    },
}

/// How the payload is sealed on the way to the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seal {
    /// The labelled SHA-512 pair over the FairPlay key, the session id and the
    /// pairing secret — what every byte-stream receiver computes.
    Derived,
    /// The FairPlay key and the SETUP's IV as they stand, which is what the
    /// receivers in the RAOP line have been seen decrypting.
    RawKey,
    /// Not at all: a receiver whose FairPlay exchange answers an echo has no key
    /// for us to match, and its advertised formats can include "none".
    Clear,
}

impl Seal {
    /// What this seal is called in the ladder's own words.
    fn label(&self) -> &'static str {
        match self {
            Seal::Derived => "derived",
            Seal::RawKey => "fairplay",
            Seal::Clear => "clear",
        }
    }
}

/// One complete answer to "what does this receiver take on the media port".
///
/// Nothing in a receiver's answers says it. A `Transport:` header names a port,
/// not a framing, and the pairing exchanges in this line answer stubs — so the
/// only thing that tells the shapes apart is what the receiver does with each of
/// them. They are therefore rungs: try the proven one, and when the receiver
/// shows it did not take the stream, reopen the session as the next rung instead
/// of asking the user for another receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaDialect {
    /// Whether the record rides inside an RTP packet or is the datagram itself.
    pub rtp: bool,
    /// Whether the 128-byte mirror header rides in front of the payload.
    pub record: bool,
    pub seal: Seal,
}

impl MediaDialect {
    /// The shape the surveyed receivers take: the record inside RTP, sealed with
    /// the derived pair. The debug switches still override it, because a probe
    /// run is exactly where a single knob is meant to be turned by hand.
    pub fn standard() -> Self {
        Self {
            rtp: std::env::var_os("AEROSEND_MIRROR_UDP_NORTP").is_none(),
            record: std::env::var_os("AEROSEND_MIRROR_UDP_PLAIN").is_none(),
            seal: if std::env::var_os("AEROSEND_MIRROR_UDP_CLEAR").is_some() {
                Seal::Clear
            } else if std::env::var_os("AEROSEND_MIRROR_UDP_RAWKEY").is_some() {
                Seal::RawKey
            } else {
                Seal::Derived
            },
        }
    }

    /// The rungs for a session that negotiated its media as datagrams, most
    /// proven first. The first is what every receiver surveyed so far takes; the
    /// rest are the shapes a receiver that reads records straight off the
    /// datagram, or that keeps no key of ours, is left needing.
    ///
    /// A byte-stream session varies on its own axis instead — see
    /// [`StreamFraming`] — because there the seal comes out of the handshake and
    /// only the framing is a question the receiver answers with its silence.
    pub fn ladder() -> Vec<Self> {
        [
            (true, true, Seal::Derived),
            (false, true, Seal::Derived),
            (false, true, Seal::RawKey),
            (false, true, Seal::Clear),
        ]
        .into_iter()
        .map(|(rtp, record, seal)| Self {
            rtp,
            record,
            seal,
        })
        .collect()
    }

    /// What this rung says the receiver takes, for the log the user is shown when
    /// a session is reopened on the next one.
    pub fn label(&self) -> String {
        format!(
            "{}{}{} key",
            if self.rtp { "rtp" } else { "bare" },
            if self.record { "+record" } else { "" },
            self.seal.label()
        )
    }
}

/// How a receiver reads records off the mirroring byte stream.
///
/// `Bare` is what the surveyed AirPlay 1 receivers take: the 128-byte header
/// names its own payload, so nothing else has to. `Prefixed` puts a big-endian
/// `u16` in front of each record counting the header too, which is the shape
/// 乐播投屏 reads — measured, not guessed: with the prefix its session held for
/// the whole run and without it the same records killed the socket in under two
/// seconds. Like the datagram dialects, no answer of the receiver's says which
/// one it wants, so both are rungs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFraming {
    Bare,
    Prefixed,
}

impl StreamFraming {
    /// The byte stream every receiver in this line has been taken on first.
    pub fn ladder() -> Vec<Self> {
        vec![Self::Bare, Self::Prefixed]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bare => "裸记录",
            Self::Prefixed => "带长度前缀的记录",
        }
    }
}

/// Where the frames go.
///
/// The byte stream is the dialect every surveyed receiver takes the picture on,
/// and the datagram side is the one a receiver in the RAOP line asks for: it names
/// a UDP socket in its `Transport:` answer, so the mirror record has to arrive
/// inside an RTP packet rather than on a connection.
enum Sink {
    Tcp(TcpStream),
    Udp(UdpSink),
}

/// The RTP half of a mirror stream.
///
/// A frame larger than one datagram is split across packets that share its
/// timestamp, with the marker on the last of them, which is how a receiver that
/// reads RTP finds the end of a picture it could not get into one buffer.
struct UdpSink {
    socket: UdpSocket,
    peer: SocketAddr,
    seq: u16,
    ssrc: u32,
    payload_type: u8,
    /// Whether the 128-byte mirror record header rides inside the datagram.
    ///
    /// The receiver's answer does not say what it expects on the port it named,
    /// and the two spellings are one byte of a header apart — a wrong guess is a
    /// black screen, not an error — so this is settled on a screen.
    /// `AEROSEND_MIRROR_UDP_PLAIN=1` is the other answer.
    record: bool,
    /// Whether the record rides in an RTP packet or as the datagram itself.
    ///
    /// PigeonCast answered the `Transport:` SETUP, named a media port, and then
    /// faulted inside its own `airplay_receiver.dll` on every RTP packet whose
    /// payload reached 16 bytes — while a bare record of 256 bytes on the same
    /// port went unnoticed. A receiver that reads records straight off the
    /// datagram is the only shape left that it does not die on, so this is the
    /// arm that tries it. `AEROSEND_MIRROR_UDP_NORTP=1` selects it.
    ///
    /// Measured on that receiver, one whole record per datagram is the shape it
    /// survives: 120 real pictures, the largest a 59 KB datagram, three runs in
    /// a row, no crash dump and the control channel still answering. It is not
    /// the shape it draws — its window did not change by a single pixel — so
    /// what is still unproven is whether it only takes a picture it can decrypt.
    no_rtp: bool,
    /// Every datagram's shape, written out while the run goes on.
    ///
    /// A receiver that faults on one sender's stream and not on another's, when
    /// both send the same pictures, can only be told apart at this line: the
    /// counter says how many frames left, this says what the socket was asked to
    /// carry. `AEROSEND_WIRE_TRACE=<path>` selects it.
    trace: Option<std::fs::File>,
    /// The clock the trace stamps its lines with.
    started: Instant,
}

/// Bytes in an RTP header.
const RTP_HEADER_LENGTH: usize = 12;
/// The largest datagram written.
const MAX_UDP_DATAGRAM: usize = 1200;
/// The most frame bytes one datagram carries: the cap above, minus the header
/// that rides in front of them, so no packet ever asks the link to fragment it.
const MAX_UDP_BODY: usize = MAX_UDP_DATAGRAM - RTP_HEADER_LENGTH;
/// The largest payload one datagram can carry whole: a UDP datagram holds
/// 65,507 bytes, and the margin is what keeps the send off the kernel's own
/// fragmentation limit. A record bigger than this is the reason a picture is
/// cut into more than one record in the bare-record dialect.
const MAX_RECORD_DATAGRAM: usize = 65_495;

/// The RTP clock a picture is stamped with: 90 kHz, from the seconds and the
/// binary fraction the mirror header carries.
fn rtp_timestamp(ntp: u64) -> u32 {
    let seconds = (ntp >> 32) as u64;
    let fraction = (ntp & 0xFFFF_FFFF) as u64;
    (seconds * 90_000 + ((fraction * 90_000) >> 32)) as u32
}

impl UdpSink {
    /// One frame out: the mirror record, inside RTP, split across as many
    /// datagrams as it needs.
    ///
    /// A datagram the kernel will not take is a picture the receiver has already
    /// fallen behind, and dropping it is what keeps the mirror thread off the
    /// socket — the alternative is a send that parks the pipeline until the
    /// buffer empties.
    fn send(&mut self, header: &[u8], payload: &[u8]) {
        let stamp = header
            .get(8..16)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map(u64::from_le_bytes)
            .unwrap_or(0);
        let ts = rtp_timestamp(stamp);
        if let Some(trace) = self.trace.as_mut() {
            use std::io::Write;
            let kind = header
                .get(4..6)
                .and_then(|b| <[u8; 2]>::try_from(b).ok())
                .map(u16::from_le_bytes)
                .unwrap_or(0xFFFF);
            let option = header
                .get(6..8)
                .and_then(|b| <[u8; 2]>::try_from(b).ok())
                .map(u16::from_le_bytes)
                .unwrap_or(0xFFFF);
            let datagrams = if self.no_rtp {
                let limit = MAX_RECORD_DATAGRAM - usize::from(self.record) * HEADER_LENGTH;
                (payload.len() + limit - 1) / limit
            } else {
                let body = usize::from(self.record) * HEADER_LENGTH + payload.len();
                (body + MAX_UDP_BODY - 1) / MAX_UDP_BODY
            };
            let _ = writeln!(
                trace,
                "{:>7.1}ms {} pt {option:#06x} payload {} in {datagrams} to {}",
                self.started.elapsed().as_secs_f64() * 1000.0,
                kind,
                payload.len(),
                self.peer
            );
        }
        if self.no_rtp {
            // A receiver that reads the record straight off the datagram takes
            // `size` from the header and copies that many bytes out of the
            // buffer it just read. Ask it to read a frame that is spread over
            // two sends and the header promises more than the datagram holds:
            // the copy runs off the end and faults inside the receiver. So the
            // unit here is one whole record per datagram, and a picture too
            // large for one datagram leaves as several records whose headers
            // each tell the truth about the bytes they ride with, repeating the
            // stamp. Splitting it that way also keeps every encrypted byte on
            // the wire, which is what keeps both keystreams in step; dropping
            // the overflow instead would desync the cipher for the rest of the
            // session.
            let limit = MAX_RECORD_DATAGRAM - usize::from(self.record) * HEADER_LENGTH;
            let mut offset = 0;
            loop {
                let take = (payload.len() - offset).min(limit);
                let mut record = Vec::with_capacity(take + HEADER_LENGTH);
                if self.record {
                    record.extend_from_slice(header);
                    record[0..4].copy_from_slice(&(take as u32).to_le_bytes());
                }
                record.extend_from_slice(&payload[offset..offset + take]);
                let _ = self.socket.send_to(&record, self.peer);
                offset += take;
                if offset >= payload.len() {
                    break;
                }
            }
            return;
        }
        let mut body = Vec::with_capacity(
            usize::from(self.record) * HEADER_LENGTH + payload.len(),
        );
        if self.record {
            body.extend_from_slice(header);
        }
        body.extend_from_slice(payload);
        let pieces = (body.len() + MAX_UDP_BODY - 1) / MAX_UDP_BODY;
        for (index, chunk) in body.chunks(MAX_UDP_BODY).enumerate() {
            let mut packet = Vec::with_capacity(RTP_HEADER_LENGTH + chunk.len());
            packet.push(0x80);
            packet.push(if index + 1 == pieces {
                0x80 | self.payload_type
            } else {
                self.payload_type
            });
            packet.extend_from_slice(&self.seq.to_be_bytes());
            self.seq = self.seq.wrapping_add(1);
            packet.extend_from_slice(&ts.to_be_bytes());
            packet.extend_from_slice(&self.ssrc.to_be_bytes());
            packet.extend_from_slice(chunk);
            let _ = self.socket.send_to(&packet, self.peer);
        }
    }
}

pub struct MirrorWriter {
    sink: Sink,
    cipher: Cipher,
    /// Debug capture of the plaintext payloads, set by `AEROSEND_DUMP_AVCC`.
    dump: Option<std::fs::File>,
    /// Queued frame bytes, oldest first, with `written` marking what the socket
    /// has already taken. Keeping whole frames in order is what lets a refused
    /// picture be dropped without breaking the framing or the keystream.
    out: Vec<u8>,
    written: usize,
    /// The stamp the codec config used, which the key frame behind it has to
    /// repeat: a receiver matches a picture to the decoder config that precedes
    /// it by their shared clock, and discards a config it cannot pair.
    pending_stamp: Option<u64>,
    /// When the socket last took a byte, or when the queue last ran dry: the
    /// caller's stall clock.
    progressed: Instant,
    pub codec_configs: u64,
    pub frames: u64,
    pub bytes: u64,
    /// Bytes the connection has actually taken, which is what a receiver's own
    /// rate counter can be compared against.
    accepted: u64,
    /// Whether every record is preceded by its own length as a big-endian u16.
    ///
    /// The receivers in the AirPlay 2 line read a byte stream as `length,
    /// record, length, record`, while the ones surveyed here have also been
    /// taken bare — a wrong guess is a black screen, not an error, so this is a
    /// [`StreamFraming`] rung rather than a constant.
    prefix: bool,
    /// Whether the pictures leave as AVCC (the AirPlay spelling) or keep the
    /// encoder's Annex-B start codes.
    ///
    /// Not a rung: a receiver that reads one of the two has read it on every
    /// session surveyed here, so this is the operator's pin
    /// (`AEROSEND_MIRROR_ANNEXB`) for the one receiver that has taken every byte
    /// of a correctly framed cleartext stream and still never shown a picture.
    annexb: bool,
    /// The parameter sets the last codec config carried, kept so that a key
    /// frame can repeat them inside its own record.
    config: Option<(Vec<u8>, Vec<u8>)>,
    /// Whether each key frame carries its own SPS and PPS.
    ///
    /// A receiver can read the config record, hand the picture to a decoder that
    /// only starts on an in-band parameter set, and report nothing: fed hundreds
    /// of kilobytes, zero frames out, no error. That is the shape this pin is
    /// for, and it is the operator's pin (`AEROSEND_MIRROR_INLINE_SPS`) — not a
    /// rung, because the senders surveyed here put the config in its own record.
    inline_sps: bool,
    /// Whether this session's records are authenticated, so that one picture is
    /// one record and no picture may be cut.
    sealed: bool,
    /// Pictures too large for one prefixed record, and the largest payload that
    /// left the box.
    ///
    /// A receiver that reads a `u16` length cannot be handed a picture wider than
    /// that, so a key frame that has to be split is a key frame its decoder will
    /// never see whole. These two numbers say whether the shape on the wire could
    /// have carried a decodable picture at all.
    pub split_pictures: u64,
    /// Pictures a sealed, prefixed session could not send at all: a sealed record
    /// is one authentication, so it cannot be cut to fit a `u16`.
    pub unsplittable: u64,
    pub largest_picture: usize,
}

/// The cipher a session's frames are sealed with.
///
/// `eiv` is the SETUP's initial vector, which only the datagram dialect has a use
/// for: the receivers in that line have been seen deriving nothing at all and
/// taking the FairPlay key and the IV as they stand, while every surveyed
/// byte-stream receiver computes the labelled SHA-512 pair. Which of the two a
/// given receiver does is not something its answers say out loud, so a ladder of
/// [`MediaDialect`] says it, and `dialect` carries the rung this session is on.
/// The seal this session writes under, when the operator named one.
///
/// A byte-stream session used to take its seal from the handshake and nothing
/// else, because every surveyed receiver in that line computes the labelled
/// SHA-512 pair. An announced key is the counter-case: the receiver holds the
/// AES key exactly as it was handed over, so the records have to be sealed with
/// it as it stands. `AEROSEND_MIRROR_SEAL=derived|fairplay|clear` says which,
/// and a wrong name says nothing rather than silently choosing.
fn seal_pin() -> Option<Seal> {
    let name = std::env::var("AEROSEND_MIRROR_SEAL").ok()?;
    let seal = match name.trim().to_ascii_lowercase().as_str() {
        "derived" => Seal::Derived,
        "fairplay" | "raw" | "rawkey" => Seal::RawKey,
        "clear" => Seal::Clear,
        other => {
            tracing::warn!("AEROSEND_MIRROR_SEAL={other} names no seal; using the ladder");
            return None;
        }
    };
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::warn!(
            "mirror seal pinned to {} (AEROSEND_MIRROR_SEAL)",
            seal.label()
        )
    });
    Some(seal)
}

fn build_cipher(
    aes_key: &[u8],
    ecdh_shared: &[u8],
    connection_id: &str,
    encrypt: bool,
    ap2_key: Option<[u8; 32]>,
    timeline_id: u64,
    media: &Arc<crate::airplay::ptp::MediaClock>,
    eiv: &[u8],
    dialect: Option<MediaDialect>,
) -> Result<Cipher> {
    if let Some(key) = ap2_key {
        return Ok(Cipher::Chacha {
            key,
            counter: 0,
            timeline: (timeline_id != 0).then_some(timeline_id),
            media: Arc::clone(media),
            last_stamp: None,
        });
    }
    if !encrypt {
        return Ok(Cipher::Clear);
    }
    if eiv.len() == 16 {
        // The datagram line: which of the three seals a receiver in it uses is
        // not something its answers say out loud, so the ladder says it and this
        // obeys. `None` is the byte-stream caller, which has no such choice
        // unless the operator names one.
        match seal_pin().or_else(|| dialect.map(|d| d.seal)).unwrap_or(Seal::Derived) {
            Seal::Clear => return Ok(Cipher::Clear),
            Seal::RawKey => return Ok(Cipher::Aes(AesCtr::new(aes_key, eiv)?)),
            Seal::Derived => {}
        }
    }
    let (key, iv) = stream_keys(aes_key, ecdh_shared, connection_id)?;
    Ok(Cipher::Aes(AesCtr::new(&key, &iv)?))
}

/// The debug capture `AEROSEND_DUMP_AVCC` asks for, if it asks for one.
fn dump_file() -> Option<std::fs::File> {
    std::env::var("AEROSEND_DUMP_AVCC")
        .ok()
        .and_then(|path| std::fs::File::create(path).ok())
}

/// The file the datagram-level trace is appended to.
fn wire_trace_file() -> Option<std::fs::File> {
    std::env::var("AEROSEND_WIRE_TRACE")
        .ok()
        .and_then(|path| std::fs::File::create(path).ok())
}

/// Whether the operator pinned the NAL spelling to Annex-B.
///
/// Logged once per process: a run whose log does not carry the line ran the AVCC
/// path, and a negative result from that run would prove nothing about this one.
fn annexb_pin() -> bool {
    if std::env::var_os("AEROSEND_MIRROR_ANNEXB").is_none() {
        return false;
    }
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::warn!("mirror NAL spelling: Annex-B start codes (AEROSEND_MIRROR_ANNEXB)")
    });
    true
}

/// Whether the operator pinned the parameter sets into every key frame.
fn inline_sps_pin() -> bool {
    if std::env::var_os("AEROSEND_MIRROR_INLINE_SPS").is_none() {
        return false;
    }
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::warn!("key frames carry their own SPS and PPS (AEROSEND_MIRROR_INLINE_SPS)")
    });
    true
}

impl MirrorWriter {
    pub fn connect(
        addr: &str,
        aes_key: &[u8],
        ecdh_shared: &[u8],
        connection_id: &str,
        encrypt: bool,
        ap2_key: Option<[u8; 32]>,
        timeline_id: u64,
        media: Arc<crate::airplay::ptp::MediaClock>,
        framing: StreamFraming,
        eiv: &[u8],
    ) -> Result<Self> {
        let stream =
            TcpStream::connect(addr).with_context(|| format!("mirror connect to {addr}"))?;
        stream.set_nodelay(true).ok();
        // A nonblocking socket is what lets `pump` report a full send buffer
        // instead of parking this thread inside the kernel.
        stream.set_nonblocking(true).ok();
        let cipher = build_cipher(
            aes_key,
            ecdh_shared,
            connection_id,
            encrypt,
            ap2_key,
            timeline_id,
            &media,
            eiv,
            None,
        )?;
        // A sealed record cannot be split: its header is the AEAD's additional
        // data, so a second header naming fewer bytes would not authenticate the
        // bytes under it. A prefixed stream that asks for a seal therefore has one
        // record per picture or none at all — `queue_bytes` drops what cannot fit
        // and counts it, because a silent drop would report a session that never
        // carried a key frame as a verdict on the seal.
        let prefix = matches!(framing, StreamFraming::Prefixed);
        let sealed = matches!(cipher, Cipher::Chacha { .. });
        Ok(Self {
            sink: Sink::Tcp(stream),
            cipher,
            dump: dump_file(),
            out: Vec::with_capacity(256 * 1024),
            written: 0,
            pending_stamp: None,
            progressed: Instant::now(),
            codec_configs: 0,
            frames: 0,
            bytes: 0,
            accepted: 0,
            prefix,
            annexb: annexb_pin(),
            config: None,
            inline_sps: inline_sps_pin(),
            sealed,
            split_pictures: 0,
            unsplittable: 0,
            largest_picture: 0,
        })
    }

    /// The same writer on the endpoint a `Transport:` SETUP named, where every
    /// frame leaves as one or more datagrams.
    ///
    /// The socket is the one the handshake bound so the transport's client ports
    /// were real; this takes it over and owns it for the life of the session.
    ///
    /// `dialect` is the rung this session is being tried on: it decides the
    /// framing and the seal, because the receiver's answers do not.
    pub fn connect_udp(
        socket: UdpSocket,
        peer: SocketAddr,
        aes_key: &[u8],
        ecdh_shared: &[u8],
        connection_id: &str,
        encrypt: bool,
        eiv: &[u8],
        media: Arc<crate::airplay::ptp::MediaClock>,
        dialect: MediaDialect,
    ) -> Result<Self> {
        // Nonblocking, because a receiver that stopped reading must not be able
        // to park the mirror thread inside the kernel the way a stalled TCP
        // connection would.
        socket.set_nonblocking(true).ok();
        let payload_type = std::env::var("AEROSEND_MIRROR_UDP_PT")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(96);
        let cipher = build_cipher(
            aes_key,
            ecdh_shared,
            connection_id,
            encrypt,
            None,
            0,
            &media,
            eiv,
            Some(dialect),
        )?;
        let sealed = matches!(cipher, Cipher::Chacha { .. });
        Ok(Self {
            sink: Sink::Udp(UdpSink {
                socket,
                peer,
                seq: rand::random(),
                ssrc: rand::random(),
                payload_type,
                record: dialect.record,
                no_rtp: !dialect.rtp,
                trace: wire_trace_file(),
                started: Instant::now(),
            }),
            cipher,
            dump: dump_file(),
            out: Vec::new(),
            written: 0,
            pending_stamp: None,
            progressed: Instant::now(),
            codec_configs: 0,
            frames: 0,
            bytes: 0,
            accepted: 0,
            // A datagram needs no length: the receiver reads one record per
            // datagram, whatever shape that record has.
            prefix: false,
            annexb: annexb_pin(),
            config: None,
            inline_sps: inline_sps_pin(),
            sealed,
            split_pictures: 0,
            unsplittable: 0,
            largest_picture: 0,
        })
    }

    /// Bytes the receiver's socket has taken, and bytes still waiting for it.
    ///
    /// A trickle on the receiver's own counter means one of two opposite things,
    /// and only these two numbers tell them apart: if nothing left this writer,
    /// the peer stopped reading and its window closed, which is a receiver that
    /// is waiting for something it was never given; if everything left and the
    /// screen is still black, the bytes arrived and the receiver could not make
    /// a picture out of them.
    pub fn progress(&self) -> (u64, usize) {
        (self.accepted, self.queued())
    }

    /// Bytes still waiting for the receiver.
    pub fn queued(&self) -> usize {
        self.out.len() - self.written
    }

    /// Bytes the connection has taken, for a run that has to be compared against
    /// the rate the receiver itself reports.
    pub fn accepted(&self) -> u64 {
        self.accepted
    }

    /// How long the socket has gone without accepting a byte, or zero when
    /// everything queued has already left.
    pub fn stalled_for(&self) -> Duration {
        if self.queued() == 0 {
            Duration::ZERO
        } else {
            self.progressed.elapsed()
        }
    }

    /// Hands the socket everything it will take right now. Never blocks.
    pub fn pump(&mut self) -> Result<()> {
        let stream = match &mut self.sink {
            Sink::Tcp(stream) => stream,
            // A datagram leaves the moment the frame is built; there is no send
            // buffer of this writer's to drain, and a receiver that stopped
            // reading is dropped by the kernel rather than by us.
            Sink::Udp(_) => return Ok(()),
        };
        while self.written < self.out.len() {
            match stream.write(&self.out[self.written..]) {
                Ok(0) => {
                    anyhow::bail!("the mirroring connection accepted nothing and is gone")
                }
                Ok(written) => {
                    self.written += written;
                    self.accepted += written as u64;
                    self.progressed = Instant::now();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("the mirroring socket refused data"),
            }
        }
        if self.written == self.out.len() {
            // Drained: the stall clock restarts, and the next queued frame is
            // the start of a new run rather than the tail of the old one.
            self.out.clear();
            self.written = 0;
            self.progressed = Instant::now();
        }
        Ok(())
    }

    fn record(&mut self, tag: u8, payload: &[u8]) {
        use std::io::Write;
        if let Some(dump) = self.dump.as_mut() {
            let _ = dump.write_all(&[tag]);
            let _ = dump.write_all(&(payload.len() as u32).to_le_bytes());
            let _ = dump.write_all(payload);
        }
    }

    fn queue_bytes(&mut self, header: &[u8], payload: &[u8]) {
        // Both dialects count the largest picture, or a datagram session reports
        // 0 bytes and reads as one that never sent a key frame.
        self.largest_picture = self.largest_picture.max(payload.len());
        match &mut self.sink {
            Sink::Tcp(_) => {
                if self.written == self.out.len() {
                    self.out.clear();
                    self.written = 0;
                    self.progressed = Instant::now();
                }
                if self.prefix {
                    // A prefix that lies is worse than no prefix: the receiver
                    // reads exactly that many bytes and hands them to the
                    // decoder, so a 300 KB key frame cannot ride under a `u16`.
                    // It leaves as several records instead, each header naming
                    // the bytes beside it and repeating the stamp, which is what
                    // the datagram line already does and what a receiver that
                    // reassembles by timestamp expects.
                    let limit = u16::MAX as usize - header.len();
                    let mut offset = 0;
                    let mut pieces = 0usize;
                    loop {
                        let take = (payload.len() - offset).min(limit);
                        let mut record = header.to_vec();
                        record[0..4].copy_from_slice(&(take as u32).to_le_bytes());
                        self.out
                            .extend_from_slice(&((header.len() + take) as u16).to_be_bytes());
                        self.out.extend_from_slice(&record);
                        self.out.extend_from_slice(&payload[offset..offset + take]);
                        offset += take;
                        pieces += 1;
                        if offset >= payload.len() {
                            break;
                        }
                    }
                    if pieces > 1 {
                        self.split_pictures += 1;
                    }
                } else {
                    self.out.extend_from_slice(header);
                    self.out.extend_from_slice(payload);
                }
            }
            Sink::Udp(udp) => udp.send(header, payload),
        }
    }

    fn queue(&mut self, header: &FrameHeader, payload: &[u8]) {
        self.queue_bytes(&header.to_bytes(), payload);
    }

    /// The parameter sets, sent once at the start and again whenever the encoder
    /// changes them. Geometry travels with the config, not with the frames.
    ///
    /// A codec config is never dropped: every key frame the receiver rebuilds
    /// needs it, so it goes into the queue ahead of the pictures behind it.
    ///
    /// Both dialects remember the stamp the config used: the receiver pairs a
    /// picture with the decoder config in front of it by their timestamps, so
    /// the key frame that follows has to carry the same one.
    pub fn write_codec_config(
        &mut self,
        sps: &[u8],
        pps: &[u8],
        source: (u32, u32),
        output: (u32, u32),
        ntp: u64,
    ) -> Result<()> {
        let payload = if self.annexb {
            annexb_config(sps, pps)
        } else {
            codec_config(sps, pps)
        };
        // Kept for the key frames that may have to repeat it.
        self.config = Some((sps.to_vec(), pps.to_vec()));
        let ntp = match &mut self.cipher {
            Cipher::Chacha { media, .. } => media.frame_stamp(ntp),
            _ => ntp,
        };
        self.pending_stamp = Some(ntp);
        let header = FrameHeader {
            size: payload.len() as u32,
            payload_type: PAYLOAD_CODEC,
            option: OPTION_CODEC,
            ntp,
            encoded: output,
            source,
            output,
        };
        // The codec config is the one payload the receiver reads in the clear.
        self.record(1, &payload);
        self.queue(&header, &payload);
        self.pump()?;
        self.codec_configs += 1;
        self.bytes += HEADER_LENGTH as u64 + payload.len() as u64;
        Ok(())
    }

    /// The once-per-second keepalive: a bare 128-byte header with the type and
    /// the `0x1e` option, no payload. Both dialects use it, and an AirPlay 1
    /// receiver that stops getting anything on the video socket drops the
    /// connection.
    pub fn write_heartbeat(&mut self) -> Result<()> {
        let mut header = [0u8; HEADER_LENGTH];
        header[4] = 2;
        header[6] = 0x1e;
        self.queue_bytes(&header, &[]);
        self.pump()
    }

    /// One coded picture: AVCC framing, then the stream cipher, then the header.
    /// The cipher state is never reset, so the receiver's keystream lines up
    /// across every frame of the connection.
    ///
    /// Returns `false` when the picture is refused because the receiver has not
    /// taken what is already queued. The check comes before the cipher runs for
    /// that reason: the keystream advances with every byte of every frame, so a
    /// frame cannot be encrypted and then dropped.
    pub fn write_video(&mut self, nalus: &[Nal], ntp: u64) -> Result<bool> {
        if self.queued() + HEADER_LENGTH >= MAX_QUEUED_BYTES {
            return Ok(false);
        }
        // AirPlay video packets carry VCL NAL units only: slices and IDRs.
        // An access unit from the encoder also has an access-unit delimiter and
        // may have SEI; those belong in neither the picture nor the decoder
        // config, and a receiver that validates the packet drops it.
        let vcl: Vec<&Nal> = nalus
            .iter()
            .filter(|nal| {
                matches!(nal.data.first().map(|byte| byte & 0x1f), Some(1..=5))
            })
            .collect();
        if vcl.is_empty() {
            return Ok(true);
        }
        let keyframe = vcl.iter().any(|nal| nal.is_idr());
        let sets: Vec<&[u8]> = match (self.inline_sps, keyframe, self.config.as_ref()) {
            (true, true, Some((sps, pps))) => vec![sps.as_slice(), pps.as_slice()],
            _ => Vec::new(),
        };
        let mut payload = if self.annexb {
            let mut out = match (self.inline_sps, keyframe, self.config.as_ref()) {
                (true, true, Some((sps, pps))) => annexb_config(sps, pps),
                _ => Vec::new(),
            };
            out.extend_from_slice(&annexb(&vcl));
            out
        } else {
            let mut out = Vec::with_capacity(
                sets.iter().map(|set| set.len() + 4).sum::<usize>()
                    + vcl.iter().map(|nal| nal.data.len() + 4).sum::<usize>(),
            );
            for set in &sets {
                out.extend_from_slice(&(set.len() as u32).to_be_bytes());
                out.extend_from_slice(set);
            }
            for nal in &vcl {
                out.extend_from_slice(&(nal.data.len() as u32).to_be_bytes());
                out.extend_from_slice(&nal.data);
            }
            out
        };
        self.record(0, &payload);
        match &mut self.cipher {
            Cipher::Aes(cipher) => {
                cipher.apply_keystream(&mut payload);
                let ntp = self.pending_stamp.unwrap_or(ntp);
                self.pending_stamp = None;
                let header = FrameHeader {
                    size: payload.len() as u32,
                    payload_type: if keyframe { PAYLOAD_IDR } else { PAYLOAD_VIDEO },
                    option: 0,
                    ntp,
                    encoded: (0, 0),
                    source: (0, 0),
                    output: (0, 0),
                };
                self.queue(&header, &payload);
            }
            Cipher::Clear => {
                let ntp = self.pending_stamp.unwrap_or(ntp);
                self.pending_stamp = None;
                let header = FrameHeader {
                    size: payload.len() as u32,
                    payload_type: if keyframe { PAYLOAD_IDR } else { PAYLOAD_VIDEO },
                    option: 0,
                    ntp,
                    encoded: (0, 0),
                    source: (0, 0),
                    output: (0, 0),
                };
                self.queue(&header, &payload);
            }
            Cipher::Chacha {
                key,
                counter,
                timeline,
                media,
                last_stamp,
            } => {
                let ntp = match self.pending_stamp.take() {
                    Some(stamp) => stamp,
                    None => media.frame_stamp(ntp),
                };
                // Two pictures inside the same millisecond would otherwise
                // arrive with one timestamp, and a receiver that schedules by
                // the clock drops what it cannot place after the last frame.
                let ntp = match last_stamp {
                    Some(previous) if ntp <= *previous => *previous + 1,
                    _ => ntp,
                };
                *last_stamp = Some(ntp);
                let mut header = [0u8; HEADER_LENGTH];
                // The receiver reads the payload as ciphertext plus a 16-byte
                // tag; the header itself travels in the clear and is the AAD.
                header[0..4]
                    .copy_from_slice(&((payload.len() + 16) as u32).to_le_bytes());
                // Asked to prefix records it cannot cut, this session has to drop
                // the picture rather than lie about its length or seal a frame it
                // then throws away — the keystream advances once per frame sent,
                // so sealing and discarding would desynchronise every later one.
                if self.prefix && payload.len() + 16 + HEADER_LENGTH > u16::MAX as usize {
                    self.unsplittable += 1;
                    return Ok(false);
                }
                header[4] = 0;
                header[5] = if keyframe { 0x10 } else { 0 };
                header[8..16].copy_from_slice(&ntp.to_le_bytes());
                header[40..48].copy_from_slice(&timeline.unwrap_or(0).to_le_bytes());
                let nonce = chacha_nonce(*counter);
                let sealed = crate::airplay::chacha::seal(key, &nonce, &header, &payload);
                *counter += 1;
                self.queue_bytes(&header, &sealed);
            }
        }
        self.pump()?;
        self.frames += 1;
        self.bytes += HEADER_LENGTH as u64 + payload.len() as u64;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplay::ptp::{compact_ms, MediaClock};
    use std::io::Read;
    use std::net::TcpListener;

    /// The ladder starts on the shape every surveyed receiver has taken, so a
    /// receiver that already works is never handed anything else on its first
    /// session: only a receiver that ends the session moves to the next rung.
    #[test]
    fn the_first_rung_is_the_shape_already_known_to_work() {
        let ladder = MediaDialect::ladder();
        assert_eq!(
            ladder[0],
            MediaDialect {
                rtp: true,
                record: true,
                seal: Seal::Derived,
            }
        );
        // The rungs behind it are the receivers that read records straight off
        // the datagram, and the ones that keep no key of ours.
        assert!(ladder[1..].iter().all(|d| !d.rtp && d.record));
        assert_eq!(
            ladder[1..]
                .iter()
                .map(|d| d.seal.label())
                .collect::<Vec<_>>()
                .join(","),
            "derived,fairplay,clear"
        );
        // The byte stream's own axis starts where the surveyed receivers have
        // already drawn a picture; only 乐播投屏 was seen needing the prefix.
        assert_eq!(
            StreamFraming::ladder(),
            vec![StreamFraming::Bare, StreamFraming::Prefixed]
        );
    }

    /// A receiver that named a UDP port in its `Transport:` answer is sent the
    /// mirror record *inside* an RTP packet: the record is the framing its
    /// decoder reads, and the RTP header is what the transport it negotiated
    /// promises. The stamp the picture carries is the one the header holds, so a
    /// decoder config and the key frame behind it land on one timestamp.
    #[test]
    fn a_udp_frame_leaves_as_rtp_with_the_record_inside() {
        let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = sink.local_addr().unwrap();
        let data = UdpSocket::bind("127.0.0.1:0").unwrap();
        let local = data.local_addr().unwrap();
        let mut writer = MirrorWriter::connect_udp(
            data,
            peer,
            &[0u8; 16],
            &[],
            "42",
            false,
            &[0u8; 16],
            Arc::new(MediaClock::new()),
            MediaDialect {
                rtp: true,
                record: true,
                seal: Seal::Derived,
            },
        )
        .expect("a datagram writer");
        let ntp = (1_700_123_456u64 << 32) | 0x8000_0000;
        let header = FrameHeader {
            size: 4,
            payload_type: PAYLOAD_IDR,
            option: 0,
            ntp,
            encoded: (0, 0),
            source: (0, 0),
            output: (0, 0),
        };
        writer.queue_bytes(&header.to_bytes(), b"abcd");
        writer.pump().expect("a datagram leaves");

        let mut packet = [0u8; 4096];
        let (length, from) = sink.recv_from(&mut packet).unwrap();
        assert_eq!(from, local, "the picture comes from the negotiated socket");
        assert_eq!(packet[0] & 0xC0, 0x80, "RTP version 2");
        assert_eq!(packet[1] & 0x7F, 96, "the default video payload type");
        assert_eq!(packet[1] & 0x80, 0x80, "the last packet of a frame");
        assert_eq!(
            u32::from_be_bytes(packet[4..8].try_into().unwrap()),
            rtp_timestamp(ntp),
            "the clock is the frame's own media time"
        );
        assert_eq!(
            length,
            RTP_HEADER_LENGTH + HEADER_LENGTH + 4,
            "the record rides whole inside the datagram"
        );
        let record = FrameHeader::parse(&packet[RTP_HEADER_LENGTH..RTP_HEADER_LENGTH + HEADER_LENGTH])
            .expect("a mirror header");
        assert_eq!((record.size, record.ntp), (4, ntp));
        assert_eq!(&packet[length - 4..length], b"abcd");
        // The size accounting is what the session log quotes as proof an IDR left;
        // it used to run only on the socket branch, so datagram sessions said 0.
        assert_eq!(writer.largest_picture, 4, "a datagram counts its pictures");
    }

    /// A picture larger than one datagram is split across packets that share its
    /// timestamp with increasing sequence numbers, because a receiver cannot
    /// rebuild a frame it cannot place.
    #[test]
    fn a_big_udp_frame_is_split_across_packets_of_one_timestamp() {
        let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = sink.local_addr().unwrap();
        let mut writer = MirrorWriter::connect_udp(
            UdpSocket::bind("127.0.0.1:0").unwrap(),
            peer,
            &[0u8; 16],
            &[],
            "42",
            false,
            &[0u8; 16],
            Arc::new(MediaClock::new()),
            MediaDialect {
                rtp: true,
                record: true,
                seal: Seal::Derived,
            },
        )
        .unwrap();
        let payload = vec![0xA5u8; MAX_UDP_DATAGRAM * 2 + 7];
        let ntp = (1_700_123_457u64 << 32) | 0x4000_0000;
        let header = FrameHeader {
            size: payload.len() as u32,
            payload_type: PAYLOAD_VIDEO,
            option: 0,
            ntp,
            encoded: (0, 0),
            source: (0, 0),
            output: (0, 0),
        };
        writer.queue_bytes(&header.to_bytes(), &payload);
        writer.pump().unwrap();

        let mut pieces = Vec::new();
        sink.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        // Roomier than the cap on purpose: a packet that came out bigger than the
        // sender promised would be truncated here and read as compliant.
        let mut packet = [0u8; 1500];
        loop {
            match sink.recv(&mut packet) {
                Ok(length) => pieces.push(packet[..length].to_vec()),
                Err(_) => break,
            }
        }
        let bodies: usize = pieces
            .iter()
            .map(|packet| packet.len() - RTP_HEADER_LENGTH)
            .sum();
        assert_eq!(bodies, HEADER_LENGTH + payload.len(), "nothing was lost");
        let stamps: Vec<u32> = pieces
            .iter()
            .map(|packet| u32::from_be_bytes(packet[4..8].try_into().unwrap()))
            .collect();
        assert!(stamps.iter().all(|stamp| *stamp == stamps[0]), "one timestamp");
        let sequences: Vec<u16> = pieces
            .iter()
            .map(|packet| u16::from_be_bytes(packet[2..4].try_into().unwrap()))
            .collect();
        for pair in sequences.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "consecutive");
        }
        let markers = pieces
            .iter()
            .filter(|packet| packet[1] & 0x80 != 0)
            .count();
        assert_eq!(markers, 1, "only the last packet ends the frame");
        assert!(
            pieces
                .iter()
                .all(|packet| packet.len() <= MAX_UDP_DATAGRAM),
            "the split keeps every packet inside one datagram: {:?}",
            pieces.iter().map(|packet| packet.len()).collect::<Vec<_>>()
        );
    }

    /// Media time is the receiver's clock plus elapsed, packed as 32.32 — the
    /// epoch the frame header is scheduled on.
    #[test]
    fn media_time_is_the_receiver_clock_plus_elapsed() {
        assert_eq!(compact_ms(1500), (1u64 << 32) | (1u64 << 31));
        assert_eq!(compact_ms(0), 0);
        assert_eq!(compact_ms(7_082_955) >> 32, 7_082);
        // A session the receiver never anchored keeps the caller's stamp rather
        // than inventing a clock the receiver cannot read.
        assert_eq!(MediaClock::new().frame_stamp(0xdead), 0xdead);
        assert_eq!(
            MediaClock::anchored(1_700_123_456_789).frame_stamp(0xdead),
            MediaClock::anchored(1_700_123_456_789).fixed()
        );
    }

    #[test]
    fn a_header_survives_the_writer_reader_round_trip() {
        let header = FrameHeader {
            size: 4096,
            payload_type: PAYLOAD_VIDEO,
            option: 0,
            ntp: (77 << 32) | 0x4000_0000,
            encoded: (0, 0),
            source: (0, 0),
            output: (0, 0),
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_LENGTH);
        assert_eq!(FrameHeader::parse(&bytes).unwrap(), header);
    }

    #[test]
    fn the_codec_config_geometry_lands_where_the_reader_looks() {
        let header = FrameHeader {
            size: 16,
            payload_type: PAYLOAD_CODEC,
            option: 0,
            ntp: 0,
            encoded: (1920, 1080),
            source: (1920, 1080),
            output: (1280, 720),
        };
        let parsed = FrameHeader::parse(&header.to_bytes()).unwrap();
        assert_eq!(parsed.encoded, (1920, 1080));
        assert_eq!(parsed.source, (1920, 1080));
        assert_eq!(parsed.output, (1280, 720));
    }

    /// On an AirPlay 2 picture, offset 40 is the clock identity rather than a
    /// geometry float, and the timestamp has to be one the receiver can place on
    /// the clock the session was anchored to.
    #[test]
    fn a_frame_header_names_the_sessions_clock_not_its_own_timestamp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let clock_id = 0x7812_3808_5952_9767;
        let media = Arc::new(MediaClock::anchored(1_700_123_456_789));
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &[],
            &[],
            "42",
            false,
            Some([5u8; 32]),
            clock_id,
            Arc::clone(&media),
            StreamFraming::Bare,
            &[],
        )
        .unwrap();
        let mut peer = listener.accept().unwrap().0;
        peer.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        let sps = vec![0x67u8, 0x42, 0x00, 0x1e];
        let pps = vec![0x68u8, 0xce, 0x38, 0x80];
        writer
            .write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), ntp_now())
            .unwrap();
        let codec = codec_config(&sps, &pps);
        let mut wire = vec![0u8; HEADER_LENGTH + codec.len()];
        peer.read_exact(&mut wire).unwrap();
        let mut config = [0u8; HEADER_LENGTH];
        config.copy_from_slice(&wire[..HEADER_LENGTH]);
        assert_eq!(
            FrameHeader::parse(&config).unwrap().encoded,
            (1920, 1080),
            "a codec config that does not name the encoded size cannot be sized"
        );
        let Cipher::Chacha { .. } = &writer.cipher else {
            panic!("an AirPlay 2 writer lost its cipher");
        };
        let codec_stamp = u64::from_le_bytes(config[8..16].try_into().unwrap());
        assert_eq!(
            u16::from_le_bytes(config[4..6].try_into().unwrap()),
            PAYLOAD_CODEC,
            "a parameter set the receiver does not read as one is a frame it cannot decode"
        );
        assert_eq!(
            u16::from_le_bytes(config[6..8].try_into().unwrap()),
            OPTION_CODEC,
            "a parameter set without the option every receiver expects is a packet it skips"
        );
        assert!(
            codec_stamp >= MediaClock::anchored(1_700_123_456_789).frame_stamp(0),
            "the codec config was stamped before the session clock"
        );

        writer
            .write_video(
                &[Nal {
                    data: vec![0x65, 1, 2, 3],
                }],
                ntp_now(),
            )
            .unwrap();
        peer.read_exact(&mut config).unwrap();
        assert_eq!(
            u64::from_le_bytes(config[40..48].try_into().unwrap()),
            clock_id,
            "the timeline field is not the clock the session named"
        );
        assert_eq!(
            config[5], 0x10,
            "an IDR the receiver does not read as a key frame cannot start a decoder"
        );
        assert_eq!(
            u64::from_le_bytes(config[8..16].try_into().unwrap()),
            codec_stamp,
            "the key frame did not reuse the codec stamp"
        );
    }

    /// Two pictures inside one millisecond must still reach the receiver in
    /// increasing order, or the second is a frame the clock cannot place.
    #[test]
    fn stamps_never_go_backwards() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &[],
            &[],
            "42",
            false,
            Some([5u8; 32]),
            1,
            Arc::new(MediaClock::anchored(1_700_123_456_789)),
            StreamFraming::Bare,
            &[],
        )
        .unwrap();
        let _peer = listener.accept().unwrap().0;
        // Nothing reads this connection: the assertions are about the stamps the
        // writer puts on the frames, and the socket backlog holds them.
        let picture = || {
            vec![Nal {
                data: vec![0x41, 1, 2, 3],
            }]
        };
        let mut previous = 0u64;
        for _ in 0..5 {
            writer.write_video(&picture(), ntp_now()).unwrap();
            let Cipher::Chacha { last_stamp, .. } = &writer.cipher else {
                panic!("an AirPlay 2 writer lost its cipher");
            };
            let stamp = last_stamp.unwrap();
            assert!(stamp > previous, "{stamp} did not advance past {previous}");
            previous = stamp;
        }
    }

    /// An AirPlay 1 receiver starts its decoder from the parameter set in front
    /// of a key frame, and it pairs the two by their timestamp: a config marked
    /// as a picture, or a key frame stamped after its own config, is a session
    /// that paints black forever. The keystream has to line up with that reader
    /// too, so the same frame is decrypted on the way back.
    #[test]
    fn an_airplay_1_key_frame_pairs_with_its_parameter_set() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let aes_key = [3u8; 16];
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &aes_key,
            &[],
            "42",
            true,
            None,
            0,
            Arc::new(MediaClock::new()),
            StreamFraming::Bare,
            &[],
        )
        .unwrap();
        let mut peer = listener.accept().unwrap().0;
        peer.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let (mirror_key, mirror_iv) = stream_keys(&aes_key, &[], "42").unwrap();
        let mut decipher = AesCtr::new(&mirror_key, &mirror_iv).unwrap();

        let sps = vec![0x67u8, 0x42, 0x00, 0x1e];
        let pps = vec![0x68u8, 0xce, 0x38, 0x80];
        let stamp = ntp_now();
        writer
            .write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp)
            .unwrap();
        let codec = codec_config(&sps, &pps);
        let mut wire = vec![0u8; HEADER_LENGTH + codec.len()];
        peer.read_exact(&mut wire).unwrap();
        assert_eq!(&wire[128..], codec.as_slice(), "a config is not encrypted");
        assert_eq!(u16::from_le_bytes(wire[4..6].try_into().unwrap()), PAYLOAD_CODEC);
        assert_eq!(u16::from_le_bytes(wire[6..8].try_into().unwrap()), OPTION_CODEC);

        // The picture is stamped by its own clock call, a microsecond or two
        // later than the config: the writer has to replace it with the config's.
        writer
            .write_video(
                &[Nal { data: vec![0x65, 1, 2, 3] }],
                stamp + 1_000,
            )
            .unwrap();
        let mut wire = vec![0u8; HEADER_LENGTH + 8];
        peer.read_exact(&mut wire).unwrap();
        let header = &wire[..HEADER_LENGTH];
        assert_eq!(header[4], 0, "the low byte of an AirPlay 1 video type");
        assert_eq!(
            header[5], 0x10,
            "an IDR the receiver does not read as a key frame cannot start a decoder"
        );
        assert_eq!(u16::from_le_bytes(header[6..8].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(header[8..16].try_into().unwrap()), stamp);
        assert_eq!(u32::from_le_bytes(header[0..4].try_into().unwrap()), 8);
        let mut picture = wire[HEADER_LENGTH..].to_vec();
        decipher.apply_keystream(&mut picture);
        assert_eq!(picture, avcc(&[Nal { data: vec![0x65, 1, 2, 3] }]));

        // The keepalive is a bare header: a receiver that stops getting anything
        // on this socket closes it.
        writer.write_heartbeat().unwrap();
        let mut wire = vec![0u8; HEADER_LENGTH];
        peer.read_exact(&mut wire).unwrap();
        assert_eq!(wire[4], 2, "a keepalive the receiver reads as a picture");
        assert_eq!(u16::from_le_bytes(wire[6..8].try_into().unwrap()), 0x001e);
        assert_eq!(u32::from_le_bytes(wire[0..4].try_into().unwrap()), 0);
        assert!(wire[8..16].iter().all(|byte| *byte == 0), "a keepalive advances no keystream");

        // The next picture carries its own stamp again, and a delta frame carries
        // no key-frame bit.
        writer
            .write_video(&[Nal { data: vec![0x41, 1, 2, 3] }], stamp + 40_000)
            .unwrap();
        let mut wire = vec![0u8; HEADER_LENGTH + 8];
        peer.read_exact(&mut wire).unwrap();
        assert_eq!(wire[5], 0, "a delta frame marked as a key frame");
        assert_eq!(
            u64::from_le_bytes(wire[8..16].try_into().unwrap()),
            stamp + 40_000
        );
        let mut picture = wire[HEADER_LENGTH..].to_vec();
        decipher.apply_keystream(&mut picture);
        assert_eq!(picture, avcc(&[Nal { data: vec![0x41, 1, 2, 3] }]));
    }

    #[test]
    fn the_ntp_field_carries_the_wall_clock() {
        let ntp = ntp_now();
        let seconds = ntp >> 32;
        // Well past 2020 and well before 2100, and never the Unix epoch: a
        // receiver that compares this with its own clock would see a 70-year
        // error if the offset were missing.
        assert!(seconds > 3_800_000_000, "ntp seconds {seconds}");
        let fraction = ntp & 0xffff_ffff;
        assert!(fraction < (1u64 << 32));
        let micros = (fraction as u128 * 1_000_000) >> 32;
        assert!(micros < 1_000_000, "subsecond {micros} out of range");
    }

    /// The receiver reads the SPS length at bytes 6-7 and the PPS length three
    /// bytes after the SPS; a codec config it cannot parse means no key frame is
    /// ever decodable, so the layout is checked against those offsets directly.
    #[test]
    fn the_codec_config_uses_the_avcc_layout_the_receiver_reads() {
        let sps = vec![0x67u8, 0x42, 0x00, 0x1e, 0xab, 0xcd];
        let pps = vec![0x68u8, 0xce, 0x38, 0x80];
        let data = codec_config(&sps, &pps);

        assert_eq!(data[0], 1);
        // The low two bits are the NAL length size minus one; the six above
        // them are reserved *as ones*, which is what Apple's own captures have.
        assert_eq!(data[4], 0xff, "length size 4 with the reserved bits set");
        assert_eq!(data[5] & 0x07, 1, "one pps");
        assert_eq!(u16::from_be_bytes([data[6], data[7]]) as usize, sps.len());
        let sps_end = 8 + sps.len();
        assert_eq!(&data[8..sps_end], sps.as_slice());
        assert_eq!(data[sps_end], 1);
        let pps_length =
            u16::from_be_bytes([data[sps_end + 1], data[sps_end + 2]]) as usize;
        assert_eq!(pps_length, pps.len());
        assert_eq!(&data[sps_end + 3..sps_end + 3 + pps_length], pps.as_slice());
        // The profile and level come from the SPS so a receiver can pick a
        // decoder before it has seen a slice.
        assert_eq!(data[1], 0x42);
        assert_eq!(data[3], 0x1e);
    }

    #[test]
    fn avcc_prefixes_every_nal_with_a_big_endian_length() {
        let nalus = vec![
            Nal {
                data: vec![0x65, 1, 2, 3],
            },
            Nal {
                data: vec![0x41, 4],
            },
        ];
        assert_eq!(
            avcc(&nalus),
            vec![0, 0, 0, 4, 0x65, 1, 2, 3, 0, 0, 0, 2, 0x41, 4]
        );
    }

    /// The spelling `AEROSEND_MIRROR_ANNEXB` selects: a start code where the
    /// length used to be, and a config that is the parameter sets themselves.
    /// Round-tripping the whole wire through the project's own Annex-B reader is
    /// the part that matters — a payload a start-code parser cannot walk is the
    /// black screen this rung exists to test for.
    #[test]
    fn annexb_puts_every_nal_behind_a_start_code() {
        let nalus = vec![
            Nal {
                data: vec![0x65, 1, 2, 3],
            },
            Nal { data: vec![0x41, 4] },
        ];
        let refs: Vec<&Nal> = nalus.iter().collect();
        assert_eq!(
            annexb(&refs),
            vec![0, 0, 0, 1, 0x65, 1, 2, 3, 0, 0, 0, 1, 0x41, 4]
        );

        let sps = vec![0x67u8, 1, 2];
        let pps = vec![0x68u8, 3];
        let mut wire = annexb_config(&sps, &pps);
        wire.extend_from_slice(&annexb(&refs));

        let mut parser = crate::airplay::h264::AnnexBParser::new();
        parser.push(&wire);
        let mut headers = Vec::new();
        while let Some(nal) = parser.next_nal() {
            headers.push(nal.data[0]);
        }
        if let Some(nal) = parser.finish() {
            headers.push(nal.data[0]);
        }
        assert_eq!(headers, vec![0x67, 0x68, 0x65, 0x41]);
    }

    /// The keystream is defined by the label, the decimal connection id and the
    /// FairPlay-derived key, so a fixed vector pins all three.
    #[test]
    fn stream_keys_match_a_frozen_vector() {
        let aes_key = [0x42u8; 16];
        let shared = [0x21u8; 32];
        let (key, iv) = stream_keys(&aes_key, &shared, "123456789012").unwrap();
        let mut check = Sha512::new();
        check.update(&aes_key);
        check.update(&shared);
        let eaes = check.finalize();
        let mut expected = Sha512::new();
        expected.update(b"AirPlayStreamKey");
        expected.update(b"123456789012");
        expected.update(&eaes[..16]);
        assert_eq!(key.to_vec(), expected.finalize()[..16].to_vec());
        assert_ne!(key, iv);
    }

    #[test]
    fn stream_keys_reject_short_key_material() {
        assert!(stream_keys(&[0u8; 15], &[0u8; 32], "1").is_err());
        assert!(stream_keys(&[0u8; 16], &[0u8; 31], "1").is_err());
    }

    /// The two shapes are not interchangeable. The no-hash derivation — what
    /// `AEROSEND_AP1_NO_ECDH_HASH=1` asks for — seals with the FairPlay key as it
    /// stands, while a buffer of thirty-two zeros hashes on as if it were a real
    /// secret, and that is the shape a receiver which never paired was seen
    /// decrypting on screen. Choosing wrong is a black screen rather than an error.
    #[test]
    fn the_unhashed_shape_is_not_the_same_keystream_as_a_zeroed_one() {
        let aes_key = [0x42u8; 16];
        let unhashed = stream_keys(&aes_key, &[], "7").unwrap();
        let mut expected = Sha512::new();
        expected.update(b"AirPlayStreamKey");
        expected.update(b"7");
        expected.update(&aes_key);
        assert_eq!(unhashed.0.to_vec(), expected.finalize()[..16].to_vec());
        assert_ne!(unhashed, stream_keys(&aes_key, &[1u8; 32], "7").unwrap());
        // The shape this sender used to hand a keyless session: a secret of all
        // zeroes. It has a length, so it is hashed with, and it is a different
        // keystream from the one a receiver with no pairing at all derives.
        assert_ne!(
            unhashed,
            stream_keys(&aes_key, &[0u8; 32], "7").unwrap(),
            "thirty-two zero bytes are a secret, not the absence of one"
        );
    }

    /// Encryption is a single stream across frames: two frames encrypted in
    /// sequence must not be the same as each frame encrypted from a fresh
    /// cipher, which is exactly the mistake that makes a receiver's first frame
    /// decode and the rest show as noise.
    #[test]
    fn the_cipher_runs_on_across_frames() {
        let key = [7u8; 16];
        let iv = [9u8; 16];
        let frame_a = vec![0xaau8; 1000];
        let frame_b = vec![0xbbu8; 1000];

        let mut continuous = AesCtr::new(&key, &iv).unwrap();
        let first = continuous.process(&frame_a);
        let second = continuous.process(&frame_b);

        let mut restarted = AesCtr::new(&key, &iv).unwrap();
        assert_eq!(restarted.process(&frame_a), first);
        let mut fresh = AesCtr::new(&key, &iv).unwrap();
        let solo = fresh.process(&frame_b);
        assert_ne!(solo, second, "the counter must not restart between frames");
    }

    /// The queue is emptied by handing it to a peer that reads; the writer only
    /// moves bytes when the thread that owns it calls `pump`.
    fn drain(writer: &mut MirrorWriter) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while writer.queued() > 0 {
            writer.pump().unwrap();
            if writer.queued() > 0 {
                assert!(Instant::now() < deadline, "the socket never drained");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// A receiver that stops reading must cost the session as few frames as
    /// possible and no framing or keystream damage. Those are the same
    /// assertion: the keystream advances with every encrypted byte, so a frame
    /// that is encrypted and then dropped would decrypt the rest of the session
    /// into noise.
    ///
    /// The backlog is fabricated rather than accumulated through the socket,
    /// because how many bytes a loopback connection takes before it reports
    /// `WouldBlock` is the OS's choice, not the writer's.
    #[test]
    fn a_refused_frame_leaves_the_keystream_aligned() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let aes_key = [3u8; 16];
        let shared = [0u8; 32];
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &aes_key,
            &shared,
            "42",
            true,
            None,
            0,
            Arc::new(MediaClock::new()),
            StreamFraming::Bare,
            &[],
        )
        .unwrap();
        let peer = listener.accept().unwrap().0;
        // Reading runs on its own thread for the whole session, so the writer
        // can always hand bytes over.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut peer = peer;
            let mut all = Vec::new();
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                match peer.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => all.extend_from_slice(&chunk[..read]),
                }
            }
            let _ = tx.send(all);
        });

        let sps = vec![0x67u8, 0x42, 0x00, 0x1e];
        let pps = vec![0x68u8, 0xce, 0x38, 0x80];
        writer
            .write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), 0)
            .unwrap();

        // The pattern comes from the frame index, so a reordered, duplicated or
        // skipped frame cannot pass the read-back check.
        fn picture(index: u8) -> Nal {
            // A non-IDR slice header (type 1) keeps the unit inside the VCL
            // filter; the pattern after it is what the test reads back.
            let mut data = vec![0x41u8];
            data.extend((0..64 * 1024 - 1).map(|at| (at as u8).wrapping_add(index)));
            Nal { data }
        }
        let mut accepted: Vec<Vec<u8>> = Vec::new();
        let first = picture(0);
        accepted.push(avcc(&[first.clone()]));
        assert!(writer.write_video(&[first.clone()], ntp_now()).unwrap());
        drain(&mut writer);

        let frames_before = writer.frames;
        let bytes_before = writer.bytes;
        // The receiver stops reading: the queue is at the watermark.
        writer.out.resize(MAX_QUEUED_BYTES, 0);
        let second = picture(1);
        accepted.push(avcc(&[second.clone()]));
        assert!(
            !writer.write_video(&[second.clone()], ntp_now()).unwrap(),
            "a full queue still accepted a frame"
        );
        assert_eq!(writer.frames, frames_before, "a refused frame was counted");
        assert_eq!(writer.bytes, bytes_before, "a refused frame was billed");
        assert_eq!(
            writer.out.len(),
            MAX_QUEUED_BYTES,
            "a refused frame was queued"
        );

        // The receiver comes back, and the frame that was refused is sent for
        // real: it must land exactly where a cipher that only ever saw the
        // accepted frames expects it.
        writer.out.clear();
        writer.written = 0;
        assert!(writer.write_video(&[second], ntp_now()).unwrap());
        drain(&mut writer);

        let Sink::Tcp(stream) = &writer.sink else {
            unreachable!("this test writes to a byte-stream connection");
        };
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let wire = rx.recv().unwrap();

        let (mirror_key, mirror_iv) = stream_keys(&aes_key, &shared, "42").unwrap();
        let mut decipher = AesCtr::new(&mirror_key, &mirror_iv).unwrap();
        let codec = codec_config(&sps, &pps);
        let mut at = 0usize;
        let mut frames_read = 0usize;
        while at < wire.len() {
            let header = FrameHeader::parse(&wire[at..]).unwrap();
            at += HEADER_LENGTH;
            assert!(
                at + header.size as usize <= wire.len(),
                "a header claims more bytes than arrived"
            );
            let payload = &wire[at..at + header.size as usize];
            at += header.size as usize;
            if header.payload_type == PAYLOAD_CODEC {
                assert_eq!(payload, codec.as_slice());
                continue;
            }
            assert_eq!(
                payload,
                decipher.process(&accepted[frames_read]).as_slice(),
                "frame {frames_read} arrived out of order or with a broken keystream"
            );
            frames_read += 1;
        }
        assert_eq!(at, wire.len(), "the writer left the framing uneven");
        assert_eq!(frames_read, accepted.len());
    }

    /// A receiver's answers never say whether its byte stream is `length,
    /// record, length, record`, so the one thing this writer can guarantee is
    /// what it puts on the wire when the rung asks for the prefix: every record
    /// preceded by its own size, header included, big-endian.
    #[test]
    fn a_prefixed_stream_names_the_size_of_every_record() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &[3u8; 16],
            &[0u8; 32],
            "42",
            false,
            None,
            0,
            Arc::new(MediaClock::new()),
            StreamFraming::Prefixed,
            &[],
        )
        .unwrap();
        let mut peer = listener.accept().unwrap().0;
        writer.write_heartbeat().unwrap();
        drain(&mut writer);
        let mut wire = [0u8; 2 + HEADER_LENGTH];
        peer.read_exact(&mut wire).unwrap();
        assert_eq!(
            u16::from_be_bytes([wire[0], wire[1]]) as usize,
            HEADER_LENGTH,
            "the prefix does not count what it is in front of"
        );
        assert_eq!(
            u16::from_le_bytes([wire[2 + 6], wire[2 + 7]]),
            0x001e,
            "the record behind the prefix is not the heartbeat"
        );
    }

    /// The 乐播投屏 measurement that decided this: prefixed records survived, and
    /// the session ended exactly on the picture whose length cannot fit a `u16`.
    /// So a oversized frame has to arrive as records each naming the bytes it
    /// really rides with, and a receiver that reassembles by timestamp has to be
    /// able to tell they are one picture — the same stamp and the same type in
    /// every header.
    #[test]
    fn a_picture_too_large_for_a_prefix_leaves_as_truthful_records() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &[3u8; 16],
            &[0u8; 32],
            "42",
            false,
            None,
            0,
            Arc::new(MediaClock::new()),
            StreamFraming::Prefixed,
            &[],
        )
        .unwrap();
        let mut peer = listener.accept().unwrap().0;

        let limit = u16::MAX as usize - HEADER_LENGTH;
        let picture = vec![0x65u8; limit * 2 + 777];
        let body = picture.len() + 4;
        let pieces = body.div_ceil(limit);
        let expected = pieces * (HEADER_LENGTH + 2) + body;
        let reader = std::thread::spawn(move || {
            let mut wire = vec![0u8; expected];
            peer.read_exact(&mut wire).unwrap();
            wire
        });

        writer
            .write_video(&[Nal { data: picture.clone() }], 1_700_000_000)
            .unwrap();
        drain(&mut writer);
        let wire = reader.join().unwrap();

        let stamp = u64::from_le_bytes(wire[2 + 8..2 + 16].try_into().unwrap());
        let mut at = 0;
        let mut rebuilt = Vec::new();
        for piece in 0..pieces {
            let take = (body - piece * limit).min(limit);
            let declared = u16::from_be_bytes([wire[at], wire[at + 1]]) as usize;
            at += 2;
            assert_eq!(
                declared,
                HEADER_LENGTH + take,
                "fragment {piece} names {declared} instead of its own record"
            );
            let header = &wire[at..at + HEADER_LENGTH];
            assert_eq!(
                u64::from_le_bytes(header[8..16].try_into().unwrap()),
                stamp,
                "fragment {piece} lost the picture's timestamp"
            );
            assert_eq!(
                u16::from_le_bytes([header[4], header[5]]),
                PAYLOAD_IDR,
                "fragment {piece} no longer says it belongs to a key frame"
            );
            assert_eq!(
                u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize,
                take,
                "fragment {piece} names a payload it does not ride with"
            );
            at += HEADER_LENGTH;
            rebuilt.extend_from_slice(&wire[at..at + declared - HEADER_LENGTH]);
            at += declared - HEADER_LENGTH;
        }
        assert_eq!(at, wire.len(), "the framed stream is not the stream sent");
        // The stream is in the clear for this writer, so the payloads are the
        // AVCC picture and can be compared byte for byte.
        let mut want = Vec::new();
        want.extend_from_slice(&(picture.len() as u32).to_be_bytes());
        want.extend_from_slice(&picture);
        assert_eq!(rebuilt, want, "the fragments are not one picture");
    }

    /// The same limit on the sealed rung has no honest way through: a sealed
    /// frame is one authentication unit, so it arrives whole or not at all. What
    /// has to be true either way is that the writer says which of its two `false`
    /// returns this was — a session that never put an IDR on the wire used to
    /// report itself as one the receiver stopped reading.
    #[test]
    fn a_sealed_picture_too_large_for_a_prefix_is_counted_and_not_queued() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = MirrorWriter::connect(
            &addr.to_string(),
            &[3u8; 16],
            &[0u8; 32],
            "42",
            false,
            Some([7u8; 32]),
            0,
            Arc::new(MediaClock::new()),
            StreamFraming::Prefixed,
            &[],
        )
        .unwrap();
        let mut peer = listener.accept().unwrap().0;

        // Header, the 4-byte AVCC length and the 16-byte tag all ride inside the
        // `u16` that names the record, so this picture is over by more than a
        // byte and cannot be shortened into fitting.
        let picture = vec![0x65u8; u16::MAX as usize - HEADER_LENGTH];
        assert!(
            !writer
                .write_video(&[Nal { data: picture }], 1_700_000_000)
                .unwrap(),
            "a sealed record wider than its own prefix was reported as sent"
        );
        assert_eq!(writer.unsplittable, 1);
        assert_eq!(writer.frames, 0);
        assert_eq!(writer.queued(), 0, "the dropped picture is on the wire");
        assert_eq!(writer.bytes, 0);

        // The frame behind the drop still leaves: the drop sealed nothing, so
        // the keystream never advanced and the session stays in step.
        writer
            .write_video(&[Nal { data: vec![0x41, 1, 2, 3] }], 1_700_000_001)
            .unwrap();
        drain(&mut writer);
        let mut wire = [0u8; 2 + HEADER_LENGTH + 8 + 16];
        peer.read_exact(&mut wire).unwrap();
        assert_eq!(
            u16::from_be_bytes([wire[0], wire[1]]) as usize,
            HEADER_LENGTH + 8 + 16,
            "the picture after the drop does not name its own record"
        );
        assert_eq!(writer.unsplittable, 1);
        assert_eq!(writer.frames, 1);
    }
}
