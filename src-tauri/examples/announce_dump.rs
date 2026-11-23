//! Print the announcement an AirPlay 1 sender would put on the wire, and the key
//! behind it, so a third-party implementation can check the format offline.
//!
//! ```text
//! cargo run --release --example announce_dump
//! ```
//!
//! The SDP goes to stdout as it would be sent; the AES key and IV go to stderr as
//! hex, because a verifier that RSA-decrypts `a=rsaaeskey:` with the AirPlay
//! private key has to be able to say the 16 bytes it gets back are those bytes.
//! Nothing touches a receiver: this is the one leg of the announced-key generation
//! that can be falsified without spending a session.

use anyhow::Result;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let announced = aerosend::airplay::announce::announce(Some(&aerosend::airplay::handshake::Display {
        width: 1920,
        height: 1080,
        max_fps: 30,
    }))?;
    println!("{}", announced.sdp);
    eprintln!("aes_key={}", hex(&announced.aes_key));
    eprintln!("aes_iv={}", hex(&announced.iv));
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
