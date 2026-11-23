//! Opens a mirror session and then holds the media socket without sending a
//! byte, reporting the moment the receiver closes it.
//!
//! This separates "the receiver timed the session out" from "the receiver
//! refused what arrived": a socket that closes with nothing written was never
//! judging the media.
//!
//! ```text
//! cargo run --release --example mirror_hold -- 192.168.0.37:52266 15
//! ```

use aerosend::airplay::handshake::MirrorSession;
use std::io::Read;
use std::time::{Duration, Instant};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());
    let secs: u64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let session = match MirrorSession::open(&host, port, None) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("handshake failed: {error:#}");
            return;
        }
    };
    println!(
        "session open: data port {} at {} (video_udp {:?})",
        session.data_port,
        session.mirror_addr(),
        session.video_udp.is_some()
    );

    let mut socket = match std::net::TcpStream::connect(session.mirror_addr()) {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!("mirror connect failed: {error}");
            return;
        }
    };
    socket.set_nonblocking(true).ok();
    let started = Instant::now();
    let mut buffer = [0u8; 64];
    while started.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(200));
        match socket.read(&mut buffer) {
            Ok(0) => {
                println!(
                    "[{:>5.1}s] the receiver closed the media socket",
                    started.elapsed().as_secs_f64()
                );
                return;
            }
            Ok(read) => println!(
                "[{:>5.1}s] the receiver sent {read} bytes on the media socket",
                started.elapsed().as_secs_f64()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                println!(
                    "[{:>5.1}s] media socket ended: {error}",
                    started.elapsed().as_secs_f64()
                );
                return;
            }
        }
    }
    println!(
        "the media socket was still open after {secs}s of silence"
    );
}
