//! Opens a real mirror session, then writes a chosen slice of the media
//! dialect and reports how long the receiver keeps the socket.
//!
//! The idle socket staying open proves the receiver does not time a session
//! out; this probe narrows the closure down to the record that triggers it, by
//! replaying the exact plaintext records a real run captured with
//! `AEROSEND_DUMP_AVCC`.
//!
//! ```text
//! cargo run --release --example media_probe -- 192.168.0.37:52266 \
//!     C:\path\dump.bin <mode> [seconds]
//! ```
//!
//! Modes: `config`, `idr`, `frames`, `heartbeat`, `full`.

use aerosend::airplay::h264::Nal;
use aerosend::airplay::handshake::MirrorSession;
use aerosend::airplay::mirror::{ntp_now, MediaDialect, MirrorWriter, StreamFraming};
use std::time::{Duration, Instant};

/// The `tag + u32 LE length + payload` records the writer dumps.
fn load_dump(path: &str) -> Vec<(u8, Vec<u8>)> {
    let bytes = std::fs::read(path).expect("read dump");
    let mut at = 0;
    let mut records = Vec::new();
    while at + 5 <= bytes.len() {
        let tag = bytes[at];
        let len = u32::from_le_bytes(bytes[at + 1..at + 5].try_into().unwrap()) as usize;
        let end = at + 5 + len;
        if end > bytes.len() {
            break;
        }
        records.push((tag, bytes[at + 5..end].to_vec()));
        at = end;
    }
    records
}

/// The parameter sets inside an avcC `decoderConfig`.
fn split_config(config: &[u8]) -> (Vec<u8>, Vec<u8>) {
    assert_eq!(config[0], 1, "avcC version");
    let mut at = 5;
    let sps_count = config[at] & 0x1f;
    assert_eq!(sps_count, 1, "one SPS");
    at += 1;
    let sps_len = u16::from_be_bytes([config[at], config[at + 1]]) as usize;
    let sps = config[at + 2..at + 2 + sps_len].to_vec();
    at += 2 + sps_len;
    let pps_count = config[at];
    assert_eq!(pps_count, 1, "one PPS");
    at += 1;
    let pps_len = u16::from_be_bytes([config[at], config[at + 1]]) as usize;
    let pps = config[at + 2..at + 2 + pps_len].to_vec();
    (sps, pps)
}

/// AVCC length-prefixed NAL units back into `Nal`s.
fn parse_avcc(payload: &[u8]) -> Vec<Nal> {
    let mut at = 0;
    let mut nalus = Vec::new();
    while at + 4 <= payload.len() {
        let len = u32::from_be_bytes(payload[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        if at + len > payload.len() {
            break;
        }
        nalus.push(Nal {
            data: payload[at..at + len].to_vec(),
        });
        at += len;
    }
    nalus
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let args: Vec<String> = std::env::args().collect();
    let addr = args.get(1).cloned().unwrap_or_else(|| "127.0.0.1:7000".into());
    let dump_path = args.get(2).cloned().unwrap_or_else(|| {
        eprintln!("usage: media_probe <host:port> <dump.bin> <mode> [seconds]");
        std::process::exit(2);
    });
    let mode = args.get(3).cloned().unwrap_or_else(|| "config".into());
    let secs: u64 = args
        .get(4)
        .and_then(|s| s.parse().ok())
        .unwrap_or(12);
    let fps: u64 = std::env::var("AEROSEND_PROBE_FPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let records = load_dump(&dump_path);
    // `AEROSEND_PROBE_KEEP=1` keeps only the pictures the receiver itself asked
    // for by name, which is how one picture is taken out of an otherwise
    // identical run.
    let keep: Option<Vec<usize>> = std::env::var("AEROSEND_PROBE_KEEP")
        .ok()
        .map(|list| {
            list
                .split(',')
                .filter_map(|part| part.trim().parse::<usize>().ok())
                .collect()
        });
    let config = records
        .iter()
        .find(|(tag, _)| *tag == 1)
        .map(|(_, payload)| payload.clone())
        .expect("dump carries a codec config");
    let pictures: Vec<&Vec<u8>> = records
        .iter()
        .enumerate()
        .filter(|(_, (tag, _))| *tag == 0)
        .filter(|(index, _)| match &keep {
            Some(list) => list.contains(index),
            None => true,
        })
        .map(|(_, (_, payload))| payload)
        .collect();
    println!(
        "dump: config {} bytes, {} pictures ({})",
        config.len(),
        pictures.len(),
        pictures
            .iter()
            .map(|p| p.len().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let (sps, pps) = split_config(&config);
    println!(
        "kept: {}",
        pictures
            .iter()
            .map(|p| p.len().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );

    let mut session = match MirrorSession::open(&host, port, None) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("handshake failed: {error:#}");
            return;
        }
    };
    println!(
        "session open: data port {} at {} (encrypt {} shared {})",
        session.data_port,
        session.mirror_addr(),
        session.encrypt_video,
        session.shared_secret.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );

    let shared = if std::env::var_os("AEROSEND_AP1_NO_ECDH_HASH").is_some() {
        Vec::new()
    } else {
        session.shared_secret.to_vec()
    };
    let ecdh: &[u8] = &shared;
    // The transport's sockets are kept alive for the whole run, exactly as the
    // real session keeps them: closing them changes what the receiver's own
    // feedback meets, which is a difference this probe must not introduce.
    let mut video_udp = session.video_udp.take();
    let writer = match video_udp.as_ref() {
        Some(udp) => MirrorWriter::connect_udp(
            match udp.data.try_clone() {
                Ok(socket) => socket,
                Err(error) => {
                    eprintln!("cannot clone the media socket: {error}");
                    return;
                }
            },
            udp.peer,
            &session.aes_key,
            ecdh,
            &session.connection_id.to_string(),
            session.encrypt_video,
            &session.eiv,
            std::sync::Arc::clone(&session.media),
            // The probe stays on one hand-picked dialect: the ladder is what the
            // product runs, the debug switches are what this measures.
            MediaDialect::standard(),
        ),
        // The probe walks one hand-picked rung on each axis: the ladder is what
        // the product runs, the debug switches are what this measures.
        None => MirrorWriter::connect(
            &session.mirror_addr(),
            &session.aes_key,
            ecdh,
            &session.connection_id.to_string(),
            session.encrypt_video,
            session.video_key,
            session.timeline_id,
            std::sync::Arc::clone(&session.media),
            if std::env::var_os("AEROSEND_MIRROR_TCP_PREFIX").is_some() {
                StreamFraming::Prefixed
            } else {
                StreamFraming::Bare
            },
            &session.eiv,
        ),
    };
    let mut writer = match writer {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("mirror connect failed: {error:#}");
            return;
        }
    };

    let started = Instant::now();
    let stamp = ntp_now();
    let step = |label: &str, result: anyhow::Result<()>| -> bool {
        match result {
            Ok(()) => true,
            Err(error) => {
                println!(
                    "[{:>5.2}s] {label} failed: {error:#}",
                    started.elapsed().as_secs_f64()
                );
                false
            }
        }
    };

    let beats = matches!(mode.as_str(), "heartbeat" | "full");
    let control_beat = std::env::var("AEROSEND_PROBE_BEAT").ok();
    let mut pacer = match &control_beat {
        Some(value) if value == "options" => match session.control.pacer() {
            Ok(pacer) => Some(pacer),
            Err(error) => {
                eprintln!("cannot pace the control channel: {error:#}");
                return;
            }
        },
        _ => None,
    };
    let mut due = Instant::now();

    // The real pipeline's first media record leaves about two seconds after the
    // SETUP, because the encoder is still starting. This reproduces that gap.
    if let Some(delay) = std::env::var("AEROSEND_PROBE_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_millis(delay));
    }

    match mode.as_str() {
        "config" => {
            let ok = step(
                "codec config",
                writer.write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp),
            );
            if !ok {
                return;
            }
        }
        "idr" => {
            let ok = step(
                "codec config",
                writer.write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp),
            ) && step(
                "first picture",
                writer.write_video(&parse_avcc(pictures[0]), stamp).map(|_| ()),
            );
            if !ok {
                return;
            }
        }
        "frames" => {
            let count: usize = std::env::var("AEROSEND_PROBE_FRAMES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(pictures.len());
            if !step(
                "codec config",
                writer.write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp),
            ) {
                return;
            }
            for (index, picture) in pictures.iter().take(count).enumerate() {
                std::thread::sleep(Duration::from_millis(1000 / fps.max(1)));
                let ok = step(
                    &format!("picture {index} ({})", picture.len()),
                    writer
                        .write_video(&parse_avcc(picture), ntp_now())
                        .map(|_| ()),
                );
                if !ok {
                    return;
                }
            }
        }
        // Nothing on the media channel at all: this separates "the receiver
        // cannot hold our stream" from "the receiver dies on its own once a
        // session reaches RECORD".
        "hold" => {}
        "heartbeat" => {}
        "full" => {
            if !step(
                "codec config",
                writer.write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp),
            ) {
                return;
            }
            for (index, picture) in pictures.iter().enumerate() {
                std::thread::sleep(Duration::from_millis(1000 / fps.max(1)));
                let ok = step(
                    &format!("picture {index} ({})", picture.len()),
                    writer
                        .write_video(&parse_avcc(picture), ntp_now())
                        .map(|_| ()),
                );
                if !ok {
                    return;
                }
            }
        }
        // Sustained load: the same records cycled at the session rate for the
        // whole run, which is what separates "a picture" from "a stream".
        //
        // `AEROSEND_PROBE_START` leaves pictures in front of that index out, which
        // is how one picture — the 300 KB IDR a first key frame costs — is taken
        // out of an otherwise identical run.
        "stream" => {
            let start: usize = std::env::var("AEROSEND_PROBE_START")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let pictures = &pictures[start..];
            if !step(
                "codec config",
                writer.write_codec_config(&sps, &pps, (1920, 1080), (1920, 1080), stamp),
            ) {
                return;
            }
            let mut beat = Instant::now();
            let mut report = Instant::now();
            let mut index = 0usize;
            let mut sent = 0u64;
            while started.elapsed() < Duration::from_secs(secs) {
                std::thread::sleep(Duration::from_millis(1000 / fps.max(1)));
                if let Some(pacer) = pacer.as_mut() {
                    if Instant::now() >= due {
                        due = Instant::now() + Duration::from_secs(5);
                        match pacer.beat() {
                            Ok(()) => {}
                            Err(error) => {
                                println!(
                                    "[{:>5.2}s] control OPTIONS failed: {error:#}",
                                    started.elapsed().as_secs_f64()
                                );
                                return;
                            }
                        }
                    }
                }
                let picture = pictures[index % pictures.len()];
                index += 1;
                let ok = step(
                    &format!("picture {sent} ({})", picture.len()),
                    writer
                        .write_video(&parse_avcc(picture), ntp_now())
                        .map(|_| ()),
                );
                if !ok {
                    return;
                }
                sent += 1;
                // One line a second, because the question this run answers is
                // how fast the receiver takes bytes, not whether the writer
                // still has them.
                if report.elapsed() >= Duration::from_secs(1) {
                    let (accepted, queued) = writer.progress();
                    println!(
                        "[{:>5.1}s] pictures {sent} | receiver took {accepted:>8} B \
                         ({:.1} KB/s) | queued {queued} B",
                        started.elapsed().as_secs_f64(),
                        accepted as f64 / 1024.0 / report.elapsed().as_secs_f64().max(0.001)
                    );
                    report = Instant::now();
                }
                if beat.elapsed() >= Duration::from_secs(1) {
                    beat = Instant::now();
                    if !step("heartbeat", writer.write_heartbeat()) {
                        return;
                    }
                }
            }
            println!(
                "[{:>5.2}s] streamed {sent} pictures at {fps} fps; the receiver was still there",
                started.elapsed().as_secs_f64()
            );
            return;
        }
        other => {
            eprintln!("unknown mode {other}");
            return;
        }
    }

    // Hold, with the same keepalive choices the mode above made.
    let mut last_beat = Instant::now();
    while started.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(pacer) = pacer.as_mut() {
            if Instant::now() >= due {
                due = Instant::now() + Duration::from_secs(5);
                match pacer.beat() {
                    Ok(()) => println!(
                        "[{:>5.2}s] control OPTIONS answered",
                        started.elapsed().as_secs_f64()
                    ),
                    Err(error) => {
                        println!(
                            "[{:>5.2}s] control OPTIONS failed: {error:#}",
                            started.elapsed().as_secs_f64()
                        );
                        return;
                    }
                }
            }
        }
        if beats && last_beat.elapsed() >= Duration::from_secs(1) {
            last_beat = Instant::now();
            if !step("heartbeat", writer.write_heartbeat()) {
                return;
            }
        }
        match writer.pump() {
            Ok(()) => {}
            Err(error) => {
                println!(
                    "[{:>5.2}s] pump failed: {error:#}",
                    started.elapsed().as_secs_f64()
                );
                return;
            }
        }
    }
    println!(
        "[{:>5.2}s] the receiver kept the media socket for the whole {secs}s",
        started.elapsed().as_secs_f64()
    );
}
