//! Streams system audio to one RAOP receiver and prints the sender's counters.
//!
//! ```text
//! cargo run --release --example raop_e2e -- 192.168.0.37:52244 12
//! ```
//!
//! The ear is the only judge of audio, so the run is built to be asked as two
//! cells in one sitting: without `AEROSEND_RAOP_KEYS` the L16 stream goes out in
//! the clear, with it the session announces a key and seals the payloads. A
//! speaker that plays the first and not the second holds no AirPlay private key,
//! and that is a fact about it rather than about this sender — which is exactly
//! the question a mirror screen that never leaves its spinner cannot answer.

use aerosend::capture::encoder::EncoderType;
use aerosend::stream::session::{Resolution, StreamSession, StreamSettings};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("off")),
        )
        .with_writer(std::io::stderr)
        .init();

    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:3600".to_string());
    let secs: u64 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(12);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let session = StreamSession::new();
    let running = session.running_flag();
    let settings = StreamSettings {
        audio: true,
        resolution: Resolution::Native,
        encoder: EncoderType::Auto,
        source: "primary".to_string(),
        ..Default::default()
    };

    std::thread::scope(|scope| {
        scope.spawn(|| {
            if let Err(error) = session.start(&host, port, &settings) {
                eprintln!("session failed: {error:#}");
            }
        });

        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(secs) {
            std::thread::sleep(Duration::from_millis(1000));
            let stats = session.stats();
            if let Some(error) = &stats.error {
                eprintln!("[{:>4.1}s] error: {error}", started.elapsed().as_secs_f64());
                break;
            }
            println!(
                "[{:>4.1}s] frames {:>7} packets {:>6} | {:.0} kB/s",
                started.elapsed().as_secs_f64(),
                stats.audio_frames_sent,
                stats.rtp_packets_sent,
                stats.bytes_sent as f64 / 1000.0
            );
        }

        session.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    let stats = session.stats();
    println!(
        "summary: {} audio frames, {} packets, {:.1} MB",
        stats.audio_frames_sent,
        stats.rtp_packets_sent,
        stats.audio_bytes_sent as f64 / 1_000_000.0
    );
    if let Some(error) = &stats.error {
        eprintln!("last error: {error}");
    }
}
