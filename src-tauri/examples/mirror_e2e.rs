//! Streams the screen to a real AirPlay receiver and prints the sender's
//! counters once a second.
//!
//! ```text
//! cargo run --release --example mirror_e2e -- 127.0.0.1:5000 10 [fps]
//! ```
//!
//! Comparing the same sender against different receivers separates
//! sender-side cost from receiver-side backpressure: `captured` stops advancing
//! when the socket write blocks, and `sent` lags `captured` when the encoder
//! backlog grows.

use aerosend::capture::encoder::EncoderType;
use aerosend::stream::mirror::MirrorStream;
use aerosend::stream::session::{Resolution, StreamSettings};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn main() {
    // The counters alone cannot explain a receiver that stays black, so the
    // handshake's own trace goes to stderr whenever RUST_LOG is set.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("off")),
        )
        .with_writer(std::io::stderr)
        .init();

    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:5000".to_string());
    let secs: u64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let fps: u32 = std::env::args()
        .nth(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let stream = MirrorStream::new();
    let running = stream.running_flag();
    // A receiver whose media records are capped at a `u16` length can only be
    // given a picture that fits, so the probe has to be able to ask the encoder
    // for smaller ones without rebuilding for every run.
    let mbps: u32 = std::env::var("AEROSEND_E2E_MBPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    // A `u16` length prefix caps one record just under 64 KB, and the question of
    // whether a receiver reassembles split pictures can only be asked on a run
    // where none needed splitting — hence a knob below one Mbps.
    let kbps: u32 = std::env::var("AEROSEND_E2E_KBPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(mbps * 1000);
    let resolution = match std::env::var("AEROSEND_E2E_RES").as_deref() {
        Ok("1080") => Resolution::Height1080,
        Ok("720") => Resolution::Height720,
        Ok("480") => Resolution::Height480,
        _ => Resolution::Native,
    };
    let settings = StreamSettings {
        fps,
        bitrate: kbps * 1_000,
        audio: std::env::var_os("AEROSEND_E2E_AUDIO").is_some(),
        resolution,
        encoder: EncoderType::Auto,
        source: "primary".to_string(),
    };

    std::thread::scope(|scope| {
        scope.spawn(|| {
            // No stored pairing: this example measures the sender against a
            // receiver that admits it without a code.
            if let Err(e) = stream.start(&host, port, &settings, None) {
                eprintln!("session failed: {e:#}");
            }
        });

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            std::thread::sleep(Duration::from_secs(1));
            let s = stream.stats();
            if let Some(error) = &s.error {
                eprintln!("[{:>4.1}s] error: {error}", start.elapsed().as_secs_f64());
                break;
            }
            println!(
                "[{:>4.1}s] captured {:>4} sent {:>4} dropped {:>3} | {:.1} fps {:.1} Mbps \
                 latency {:>5.0} ms | {}",
                start.elapsed().as_secs_f64(),
                s.frames_captured,
                s.access_units_sent,
                s.frames_dropped,
                s.fps,
                s.bitrate_mbps,
                s.latency_ms,
                s.resolution
            );
        }

        stream.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    let s = stream.stats();
    println!(
        "summary: captured {} sent {} dropped {} bytes {:.1} MB, last fps {:.1}, latency {:.0} ms",
        s.frames_captured,
        s.access_units_sent,
        s.frames_dropped,
        s.bytes_sent as f64 / 1_000_000.0,
        s.fps,
        s.latency_ms
    );
    if let Some(error) = &s.error {
        eprintln!("last error: {error}");
    }
}
