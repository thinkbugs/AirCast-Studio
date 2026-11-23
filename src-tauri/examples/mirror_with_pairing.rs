//! Streams the screen to a receiver this machine is already paired with, using
//! the credentials the app stored, and prints the sender's counters once a
//! second.
//!
//! ```text
//! cargo run --release --example mirror_with_pairing -- 192.168.0.109:7000 20
//! ```
//!
//! A receiver behind a pairing code or an AirPlay password needs the stored
//! identity — that is what the HAP exchange is for — and the example reads the
//! same config directory the app writes. Everything after the handshake is the
//! session the 镜像 page starts, which is the point: a receiver that shows a
//! black screen for one of the two shows it for the other.
//!
//! The log is what the run is for. `gPTP grandmaster up …` names the clock
//! identity every timing packet and every frame header carries, and the
//! receiver's first Delay_Req is the proof it locked onto that clock.

use aerosend::airplay::pair_store::PairStore;
use aerosend::capture::encoder::EncoderType;
use aerosend::stream::mirror::MirrorStream;
use aerosend::stream::session::{Resolution, StreamSettings};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_target(false)
        .init();

    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "192.168.0.109:7000".to_string());
    let secs: u64 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let config = std::env::var("APPDATA")
        .map(|dir| std::path::PathBuf::from(dir).join("com.aerosend.app"))
        .expect("no APPDATA to read the pairing from");
    let store = PairStore::new(&config);
    let device_id = format!("{host}:{port}:airplay");
    let auth = store
        .get(&device_id)
        .expect("the pairing store cannot be read")
        .unwrap_or_else(|| panic!("no pairing stored for {device_id}"));

    let stream = MirrorStream::new();
    let running = stream.running_flag();
    let settings = StreamSettings {
        fps: 30,
        bitrate: 4_000_000,
        // The same session carries the picture and the screen audio: stream 96
        // is negotiated inside the AirPlay 2 handshake, so leaving this off would
        // only prove the video half while the pump went untested.
        audio: true,
        resolution: Resolution::Native,
        encoder: EncoderType::Auto,
        source: "primary".to_string(),
    };

    std::thread::scope(|scope| {
        scope.spawn(|| {
            if let Err(error) = stream.start(&host, port, &settings, Some(auth)) {
                eprintln!("session failed: {error:#}");
            }
        });

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            std::thread::sleep(Duration::from_secs(1));
            let stats = stream.stats();
            if let Some(error) = &stats.error {
                eprintln!("[{:>4.1}s] error: {error}", start.elapsed().as_secs_f64());
                break;
            }
            println!(
                "[{:>4.1}s] captured {:>4} sent {:>4} dropped {:>3} | {:.1} fps {:.1} Mbps \
                 latency {:>5.0} ms | audio {:>6} samples {} pkt | {}",
                start.elapsed().as_secs_f64(),
                stats.frames_captured,
                stats.access_units_sent,
                stats.frames_dropped,
                stats.fps,
                stats.bitrate_mbps,
                stats.latency_ms,
                stats.audio_frames_sent,
                stats.rtp_packets_sent,
                stats.resolution
            );
        }

        stream.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    let stats = stream.stats();
    println!(
        "summary: captured {} sent {} dropped {} bytes {:.1} MB, last fps {:.1}, latency {:.0} ms",
        stats.frames_captured,
        stats.access_units_sent,
        stats.frames_dropped,
        stats.bytes_sent as f64 / 1_000_000.0,
        stats.fps,
        stats.latency_ms
    );
    if let Some(error) = &stats.error {
        eprintln!("last error: {error}");
    }
}
