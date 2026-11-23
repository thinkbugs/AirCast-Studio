//! AirPlay 2 screen audio: the ALAC frames the receiver actually plays.
//!
//! The stream number is the same as AirPlay 1's — 96 — and the payload is not.
//! An AirPlay 2 receiver expects an *uncompressed* ALAC element carrying the
//! 16-bit samples themselves, sealed with ChaCha20-Poly1305 under the pairing
//! secret, with the packet's own nonce trailing it so the receiver can open it.
//! The AES-CBC AAC the AirPlay 1 path writes goes in one ear and out of the
//! other here, which is why this is a second pump and not a flag on the first.
//!
//! The control socket carries the RTP↔presentation-clock announce. A receiver
//! holds the first frames back until it has one, and under PTP the announce
//! names the timeline identity too — fields in the wrong order make a receiver
//! accept the session and then never release a sample.

use anyhow::{anyhow, Context, Result};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use crate::airplay::ap2::{AudioStream, Timing};
use crate::airplay::chacha;
use crate::airplay::ptp::MediaClock;
use crate::capture::audio::AudioCapture;
use crate::capture::audio_encoder::AudioEncoder;
use crate::stream::session::{StreamStats, AUDIO_PAYLOAD_TYPE};

/// Samples per frame per channel — the `spf` the SETUP announced.
const SAMPLES_PER_FRAME: usize = 352;
/// Interleaved 16-bit samples for both channels.
const CHANNELS: usize = 2;
const FRAME_BYTES: usize = SAMPLES_PER_FRAME * CHANNELS * 2;
/// How often the announce repeats. A legacy NTP anchor expires far sooner than a
/// PTP one, which is why the two cadences differ by more than four times.
const PTP_SYNC_INTERVAL: Duration = Duration::from_millis(900);
const NTP_SYNC_INTERVAL: Duration = Duration::from_millis(250);
/// A pause this long needs a fresh mapping before the receiver will release what
/// comes after it, even though the sockets and counters never changed.
const RESUME_GAP: Duration = Duration::from_millis(750);
/// Packets kept so a retransmission request can be answered with the original.
const HISTORY: usize = 512;

/// Starts the screen-audio pump. Like the AirPlay 1 one, an audio problem costs
/// the sound and not the picture: it surfaces in the log and a stalled counter.
pub fn spawn(
    host: String,
    stream: AudioStream,
    timeline_id: u64,
    media: Arc<MediaClock>,
    running: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
) -> JoinHandle<Result<()>> {
    std::thread::Builder::new()
        .name("screen-audio".to_string())
        .spawn(move || -> Result<()> {
            let (remote_control, remote_data) = stream.receiver;
            stream
                .control
                .connect((host.as_str(), remote_control))
                .context("screen audio control socket")?;
            stream
                .data
                .connect((host.as_str(), remote_data))
                .context("screen audio data socket")?;
            // The same socket carries the receiver's retransmission requests, so
            // the pump reads it between frames without ever blocking on it.
            stream.control.set_nonblocking(true).ok();

            // COM interfaces are not `Send`, so capture, converter and pump all
            // live on this thread.
            let capture = AudioCapture::new().context("system audio capture is unavailable")?;
            let format = capture.format().clone();
            let mut encoder = AudioEncoder::pcm(format.clone());
            encoder.start().context("the PCM converter would not start")?;
            let mut stdout = encoder
                .take_stdout()
                .context("the PCM converter has no stdout")?;
            capture
                .start()
                .context("system audio capture would not start")?;
            info!(
                "Screen audio live: {}Hz {}ch -> ALAC verbatim {SAMPLES_PER_FRAME} samples on UDP \
                 {remote_data}, announce to UDP {remote_control} ({:?} timeline {timeline_id:#016x})",
                format.sample_rate, format.channels, stream.timing
            );

            let (chunk_tx, chunk_rx) = mpsc::sync_channel::<Vec<u8>>(16);
            let reader_running = running.clone();
            let reader = std::thread::spawn(move || {
                let mut chunk = [0u8; 8 * 1024];
                while reader_running.load(Ordering::SeqCst) {
                    match stdout.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if chunk_tx.send(chunk[..n].to_vec()).is_err() {
                                return;
                            }
                        }
                    }
                }
            });

            let mut pcm: Vec<u8> = Vec::with_capacity(4 * FRAME_BYTES);
            let mut sequence = stream.start.0;
            let mut timestamp = stream.start.1;
            let mut packets = 0u64;
            let mut bytes = 0u64;
            let mut history: VecDeque<(u16, Vec<u8>)> = VecDeque::new();
            let mut last_sent = None::<Instant>;
            let mut sync_due = Instant::now();
            let mut poll_gap = Duration::from_millis(5);
            let mut asks = 0u64;
            let mut answers = 0u64;
            let mut outcome = Ok(());

            while running.load(Ordering::SeqCst) {
                let mut fed = false;
                if let Some(chunk) = capture.poll() {
                    if encoder.send_pcm(&chunk.pcm).is_err() {
                        outcome = Err(anyhow!("the PCM converter stdin closed"));
                        break;
                    }
                    // Poll about half a buffer ahead, the same pacing the legacy
                    // pump uses, so WASAPI never backs up behind ffmpeg.
                    let frames = chunk.pcm.len() / format.block_align.max(1) as usize;
                    poll_gap = Duration::from_micros(
                        (frames as u64 * 1_000_000 / format.sample_rate.max(1) as u64 / 2)
                            .max(1_000),
                    );
                    fed = true;
                }

                // Whatever the converter has already produced goes out now: a
                // stall here becomes a hole in the timeline, and the receiver's
                // own buffer is what evens the pacing.
                let mut drained = false;
                while let Ok(chunk) = chunk_rx.try_recv() {
                    pcm.extend_from_slice(&chunk);
                    drained = true;
                }
                let mut sent_any = false;
                let mut offset = 0;
                while pcm.len() - offset >= FRAME_BYTES && outcome.is_ok() {
                    // A gap of our own opens a new boundary: the marker and the
                    // announce both say so, or the receiver sits on the frames.
                    let boundary = match last_sent {
                        None => true,
                        Some(at) => at.elapsed() > RESUME_GAP,
                    };
                    if boundary {
                        // The announce names the packet about to leave, so the
                        // receiver has the mapping before the marked frame does.
                        announce(&stream, timeline_id, &media, timestamp, true);
                    }
                    let packet = audio_packet(
                        &stream,
                        boundary,
                        sequence,
                        timestamp,
                        timeline_id,
                        &pcm[offset..offset + FRAME_BYTES],
                    );
                    if let Err(error) = stream.data.send(&packet) {
                        outcome = Err(anyhow!("screen audio send failed: {error}"));
                        break;
                    }
                    bytes += packet.len() as u64;
                    history.push_back((sequence, packet));
                    while history.len() > HISTORY {
                        history.pop_front();
                    }
                    packets += 1;
                    sent_any = true;
                    {
                        let mut s = stats.lock().unwrap();
                        s.audio_frames_sent += SAMPLES_PER_FRAME as u64;
                        s.rtp_packets_sent += 1;
                        s.audio_bytes_sent = bytes;
                    }
                    sequence = sequence.wrapping_add(1);
                    timestamp = timestamp.wrapping_add(SAMPLES_PER_FRAME as u32);
                    last_sent = Some(Instant::now());
                    offset += FRAME_BYTES;
                }
                pcm.drain(..offset);

                if let Err(error) = serve_retransmissions(&stream, &history, &mut asks, &mut answers)
                {
                    warn!("Screen audio retransmission failed: {error}");
                }

                let interval = match stream.timing {
                    Timing::Ptp => PTP_SYNC_INTERVAL,
                    Timing::Ntp => NTP_SYNC_INTERVAL,
                };
                if sync_due.elapsed() >= interval {
                    announce(&stream, timeline_id, &media, timestamp, false);
                    sync_due = Instant::now();
                }

                if outcome.is_err() {
                    break;
                }
                if !fed && !drained && !sent_any {
                    // Nothing in, nothing out: wait for the converter rather than
                    // spin a core the encoder is asking for.
                    std::thread::sleep(poll_gap);
                }
            }

            capture.stop();
            let _ = encoder.stop();
            let _ = reader.join();
            info!(
                "Screen audio pump stopped: {packets} packets, {:.2} MB, \
                 {asks} retransmission request(s) answered {answers} time(s)",
                bytes as f64 / 1_000_000.0
            );
            outcome
        })
        .expect("failed to spawn the screen audio thread")
}

/// Interleaved 16-bit samples in, one uncompressed ALAC element out.
///
/// The element carries no frame-size field: those four bytes would shift every
/// sample by one and turn the whole stream into static, even though the packet
/// still decrypts.
fn alac_verbatim_frame(pcm: &[u8]) -> Vec<u8> {
    // 3 type + 4 instance + 12 reserved + 1 has-size + 2 extra bytes + 1
    // uncompressed flag, then the samples, then the 3-bit end element.
    let bits = 23 + pcm.len() * 8 + 3;
    let mut frame = vec![0u8; bits.div_ceil(8)];
    let mut at = 0;
    write_bits(&mut frame, &mut at, 1, 3);
    write_bits(&mut frame, &mut at, 0, 4 + 12);
    write_bits(&mut frame, &mut at, 0, 1);
    write_bits(&mut frame, &mut at, 0, 2);
    write_bits(&mut frame, &mut at, 1, 1);
    for sample in pcm.chunks_exact(2) {
        write_bits(
            &mut frame,
            &mut at,
            u16::from_le_bytes([sample[0], sample[1]]) as u32,
            16,
        );
    }
    write_bits(&mut frame, &mut at, 7, 3);
    frame
}

/// Writes `count` bits of `value`, most significant first — the order an ALAC
/// element packs them, which is the opposite of the order the samples arrive in.
fn write_bits(buffer: &mut [u8], at: &mut usize, value: u32, count: u32) {
    for bit in (0..count).rev() {
        if (value >> bit) & 1 == 1 {
            buffer[*at / 8] |= 1 << (7 - *at % 8);
        }
        *at += 1;
    }
}

/// The 12-byte RTP header, the sealed payload, and the nonce that opened it.
fn audio_packet(
    stream: &AudioStream,
    boundary: bool,
    sequence: u16,
    timestamp: u32,
    timeline_id: u64,
    pcm: &[u8],
) -> Vec<u8> {
    let mut header = [0u8; 12];
    header[0] = 0x80;
    header[1] = if boundary {
        0x80 | AUDIO_PAYLOAD_TYPE
    } else {
        AUDIO_PAYLOAD_TYPE
    };
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[4..8].copy_from_slice(&timestamp.to_be_bytes());
    // A receiver locked to a PTP timeline identifies the stream by that
    // timeline and wants an empty SSRC; one running on NTP picks the stream out
    // by its connection id. Zero on the second path and the audio is accepted
    // and thrown away.
    let ssrc = match stream.timing {
        Timing::Ptp if timeline_id != 0 => 0,
        _ => (stream.stream_id & 0xFFFF_FFFF) as u32,
    };
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());

    // The 8-byte trailer is the nonce without its four leading zeroes: the
    // sequence in the first two bytes, little-endian, nothing after.
    let mut nonce = [0u8; 12];
    nonce[4..6].copy_from_slice(&sequence.to_le_bytes());
    let sealed = chacha::seal(
        &stream.key,
        &nonce,
        &header[4..12],
        &alac_verbatim_frame(pcm),
    );
    let mut packet = Vec::with_capacity(header.len() + sealed.len() + 8);
    packet.extend_from_slice(&header);
    packet.extend_from_slice(&sealed);
    packet.extend_from_slice(&nonce[4..]);
    packet
}

/// The RTP↔presentation-clock announce, in the shape the session's clock needs.
fn announce(stream: &AudioStream, timeline_id: u64, media: &MediaClock, rtp: u32, boundary: bool) {
    // The receiver is playing what it was told `latencyMin` ago, so the two
    // positions it is handed are the packet's and the packet's minus the lead.
    let rendering = rtp.wrapping_sub(stream.latency_samples);
    let packet: Vec<u8> = match stream.timing {
        Timing::Ptp if timeline_id != 0 => {
            let mut buffer = [0u8; 28];
            buffer[0] = if boundary { 0x90 } else { 0x80 };
            buffer[1] = 0xD7;
            buffer[2..4].copy_from_slice(&6u16.to_be_bytes());
            buffer[4..8].copy_from_slice(&rtp.to_be_bytes());
            buffer[8..16].copy_from_slice(&media.nanoseconds().to_be_bytes());
            buffer[16..20].copy_from_slice(&rendering.to_be_bytes());
            buffer[20..28].copy_from_slice(&timeline_id.to_be_bytes());
            buffer.to_vec()
        }
        _ => {
            let mut buffer = [0u8; 20];
            buffer[0] = if boundary { 0x90 } else { 0x80 };
            buffer[1] = 0xD4;
            buffer[2..4].copy_from_slice(&7u16.to_be_bytes());
            buffer[4..8].copy_from_slice(&rendering.to_be_bytes());
            buffer[8..16].copy_from_slice(&media.fixed().to_be_bytes());
            buffer[16..20].copy_from_slice(&rtp.to_be_bytes());
            buffer.to_vec()
        }
    };
    if let Err(error) = stream.control.send(&packet) {
        warn!("Screen audio announce failed: {error}");
    }
}

/// Answers the receiver's retransmission requests out of the packet history.
///
/// A request names a first sequence and a count; what comes back is the
/// original packet — header, ciphertext, nonce trailer — behind an 8-byte
/// retransmission header.
///
/// `asks` and `answers` count what the receiver actually asked for. A clean LAN
/// answers zero and that is not a failure, but the count is the only on-box
/// evidence of whether the receiver is reading this stream at all.
fn serve_retransmissions(
    stream: &AudioStream,
    history: &VecDeque<(u16, Vec<u8>)>,
    asks: &mut u64,
    answers: &mut u64,
) -> Result<()> {
    let mut buffer = [0u8; 128];
    while let Ok((len, _)) = stream.control.recv_from(&mut buffer) {
        if len < 4 || buffer[1] != 0xD5 {
            continue;
        }
        if *asks == 0 {
            info!(
                "the receiver is asking for screen-audio retransmissions \
                 (first request: {len} bytes)"
            );
        }
        *asks += 1;
        // Two spellings of the same request are in the field: some receivers put
        // the sequence after a full 8-byte RTP-like header, others right after
        // the first four bytes.
        let offset = if len >= 12 {
            8
        } else if len >= 8 {
            4
        } else {
            2
        };
        if len < offset + 2 {
            continue;
        }
        let requested = u16::from_be_bytes([buffer[offset], buffer[offset + 1]]);
        let count = if len >= offset + 4 {
            u16::from_be_bytes([buffer[offset + 2], buffer[offset + 3]]).max(1)
        } else {
            1
        };
        for index in 0..count {
            let sequence = requested.wrapping_add(index);
            let Some((_, packet)) = history.iter().find(|(stored, _)| *stored == sequence) else {
                continue;
            };
            let mut response = Vec::with_capacity(8 + packet.len());
            response.extend_from_slice(&[0x80, 0xD6]);
            response.extend_from_slice(&4u16.to_be_bytes());
            response.extend_from_slice(&0u32.to_be_bytes());
            response.extend_from_slice(packet);
            stream.control.send(&response)?;
            *answers += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::session::AUDIO_CLOCK;
    use std::net::UdpSocket;

    fn silence() -> Vec<u8> {
        vec![0u8; FRAME_BYTES]
    }

    /// A stream whose two sockets land on one peer socket, so what it sends is
    /// what a receiver would read.
    fn connected(timing: Timing) -> (AudioStream, UdpSocket) {
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_addr = peer.local_addr().unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let stream = test_stream(timing);
        stream.control.connect(peer_addr).unwrap();
        stream.control.set_nonblocking(true).unwrap();
        stream.data.connect(peer_addr).unwrap();
        (stream, peer)
    }

    fn test_stream(timing: Timing) -> AudioStream {
        AudioStream {
            control: UdpSocket::bind("127.0.0.1:0").unwrap(),
            data: UdpSocket::bind("127.0.0.1:0").unwrap(),
            receiver: (1, 2),
            start: (7, 4_000),
            stream_id: 0x1122_3344_5566,
            timing,
            key: [0x5A; 32],
            latency_samples: (AUDIO_CLOCK * 250 / 1000) as u32,
        }
    }

    /// The element opens as verbatim and uncompressed, and says nothing about
    /// its size: with a size field the samples all shift by four bits and the
    /// receiver hears static out of a stream that decrypts cleanly.
    #[test]
    fn a_verbatim_frame_announces_its_type_and_carries_no_size_field() {
        let frame = alac_verbatim_frame(&silence());
        assert_eq!(frame.len(), (23 + FRAME_BYTES * 8 + 3).div_ceil(8));
        assert_eq!(frame[0], 0x20, "verbatim type, and nothing else yet");
        assert_eq!(frame[1], 0x00, "instance and reserved are clear");
        assert_eq!(
            frame[2] & 0xFE,
            0x02,
            "the uncompressed flag is the only bit set before the samples"
        );
        assert_eq!(
            &frame[frame.len() - 2..],
            &[0x01, 0xC0],
            "the last sample's tail and the 111 end element"
        );
    }

    /// Reading the packed samples back is what proves the bit order: a receiver
    /// unpacks exactly this way, and a byte-swapped sample is noise.
    #[test]
    fn the_samples_of_a_verbatim_frame_read_back_as_they_came_in() {
        let mut source: Vec<u8> = Vec::with_capacity(FRAME_BYTES);
        for index in 0..SAMPLES_PER_FRAME * CHANNELS {
            source.extend_from_slice(&((index * 7 + 1) as u16).to_le_bytes());
        }
        let frame = alac_verbatim_frame(&source);
        let read = |bit: usize| ((frame[bit / 8] >> (7 - bit % 8)) & 1) as u32;
        for (index, sample) in source.chunks_exact(2).enumerate() {
            let expected = u16::from_le_bytes([sample[0], sample[1]]) as u32;
            let packed = (0..16).fold(0u32, |value, position| {
                value << 1 | read(23 + index * 16 + position)
            });
            assert_eq!(packed, expected, "sample {index}");
        }
    }

    /// The trailer is the nonce the packet was sealed with without its four
    /// leading zeroes, and the header's timestamp and SSRC are the additional
    /// data — a receiver that cannot open the first packet never asks for more.
    #[test]
    fn an_audio_packet_opens_with_only_what_the_header_and_trailer_carry() {
        let stream = test_stream(Timing::Ptp);
        let packet = audio_packet(&stream, true, 7, 4_000, 0x1122_3344_5566_7788, &silence());
        assert_eq!(packet[0], 0x80);
        assert_eq!(packet[1], 0x80 | AUDIO_PAYLOAD_TYPE, "boundary marker");
        assert_eq!(
            u16::from_be_bytes(packet[2..4].try_into().unwrap()),
            7,
            "the sequence the RECORD declared"
        );
        assert_eq!(&packet[packet.len() - 8..], &[7, 0, 0, 0, 0, 0, 0, 0]);

        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&packet[packet.len() - 8..]);
        let alac = chacha::open(
            &stream.key,
            &nonce,
            &packet[4..12],
            &packet[12..packet.len() - 8],
        )
        .expect("the packet opens with the key and the header it carries");
        assert_eq!(alac, alac_verbatim_frame(&silence()));
    }

    /// A PTP session names the stream with its timeline and leaves the SSRC
    /// empty; an NTP session has no timeline and is known by its connection id.
    #[test]
    fn the_ssrc_follows_whichever_clock_the_session_runs_on() {
        let ptp = test_stream(Timing::Ptp);
        let packet = audio_packet(&ptp, false, 1, 2, 0xDE_AD_BE_EF_F0_0D, &silence());
        assert_eq!(&packet[8..12], &[0, 0, 0, 0]);
        assert_eq!(
            packet[1],
            AUDIO_PAYLOAD_TYPE,
            "a steady packet keeps the marker clear"
        );

        let ntp = test_stream(Timing::Ntp);
        let packet = audio_packet(&ntp, false, 1, 2, 0, &silence());
        assert_eq!(
            u32::from_be_bytes(packet[8..12].try_into().unwrap()),
            (ntp.stream_id & 0xFFFF_FFFF) as u32
        );
    }

    /// The two announce shapes: the PTP one carries nanoseconds and the timeline
    /// identity, the NTP one the compact clock — and they name the current and
    /// the rendering position in each other's order.
    #[test]
    fn an_announce_names_the_clock_the_session_is_locked_to() {
        let media = MediaClock::anchored(1_500);
        // A position behind the announced lead would wrap, which is what the
        // production code does on purpose; the test names a position that has
        // already been played for longer than the lead.
        const RTP: u32 = 100_000;

        let (stream, peer) = connected(Timing::Ptp);
        announce(&stream, 0x0011_2233_4455_6677, &media, RTP, true);
        let mut buffer = [0u8; 64];
        let (len, _) = peer.recv_from(&mut buffer).unwrap();
        assert_eq!(len, 28);
        assert_eq!(&buffer[0..2], &[0x90, 0xD7]);
        assert_eq!(u16::from_be_bytes([buffer[2], buffer[3]]), 6);
        assert_eq!(u32::from_be_bytes(buffer[4..8].try_into().unwrap()), RTP);
        assert!(
            u64::from_be_bytes(buffer[8..16].try_into().unwrap()) > 0,
            "a PTP announce carries the presentation clock in nanoseconds"
        );
        assert_eq!(
            u32::from_be_bytes(buffer[16..20].try_into().unwrap()),
            RTP - stream.latency_samples
        );
        assert_eq!(
            u64::from_be_bytes(buffer[20..28].try_into().unwrap()),
            0x0011_2233_4455_6677
        );

        let (stream, peer) = connected(Timing::Ntp);
        announce(&stream, 0, &media, RTP, false);
        let (len, _) = peer.recv_from(&mut buffer).unwrap();
        assert_eq!(len, 20);
        assert_eq!(&buffer[0..2], &[0x80, 0xD4]);
        assert_eq!(u16::from_be_bytes([buffer[2], buffer[3]]), 7);
        assert_eq!(
            u32::from_be_bytes(buffer[4..8].try_into().unwrap()),
            RTP - stream.latency_samples
        );
        assert_eq!(u32::from_be_bytes(buffer[16..20].try_into().unwrap()), RTP);
    }

    /// The receiver asks with a first sequence and a count, and wants that exact
    /// packet back: a re-sealed copy would carry a different tag and be dropped.
    #[test]
    fn a_retransmission_request_answers_with_the_original_packet() {
        let (stream, peer) = connected(Timing::Ptp);
        let control_addr = stream.control.local_addr().unwrap();
        let original = audio_packet(&stream, false, 41, 900, 0, &silence());
        let mut history = VecDeque::new();
        history.push_back((41u16, original.clone()));

        let mut request = [0u8; 12];
        request[1] = 0xD5;
        request[8..10].copy_from_slice(&41u16.to_be_bytes());
        request[10..12].copy_from_slice(&1u16.to_be_bytes());
        peer.send_to(&request, control_addr).unwrap();
        let (mut asks, mut answers) = (0u64, 0u64);
        serve_retransmissions(&stream, &history, &mut asks, &mut answers).unwrap();
        assert_eq!((asks, answers), (1, 1), "one request, one answer");

        let mut answer = [0u8; 4096];
        let (len, _) = peer.recv_from(&mut answer).unwrap();
        assert_eq!(&answer[0..2], &[0x80, 0xD6]);
        assert_eq!(u16::from_be_bytes([answer[2], answer[3]]), 4);
        assert_eq!(&answer[8..len], original.as_slice());
    }
}
