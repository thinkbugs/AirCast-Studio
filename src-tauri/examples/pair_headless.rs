//! Pair a receiver that shows a four-digit code, without opening the app.
//!
//! ```text
//! cargo run --example pair_headless -- 192.168.0.109:7000
//! ```
//!
//! The receiver shows the code only after `/pair-pin-start` and accepts it once,
//! on the connection that asked — so this holds one `Control` open through M1..M6
//! exactly like the app's pairing dialog does. The code itself arrives through a
//! file (default `%TEMP%\aerosend-code.txt`, override with a second argument)
//! because a background run has no terminal to read from; writing it is how the
//! person at the receiver's screen answers the prompt.
//!
//! The credentials land in the same store the app writes, under
//! `<host>:<port>:airplay`, which is what `mirror_with_pairing` then reads.

use anyhow::{bail, Context, Result};
use aerosend::airplay::control::Control;
use aerosend::airplay::pair_setup::PairSetup;
use aerosend::airplay::pair_store::PairStore;
use aerosend::airplay::tlv::Tlv8;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The HAP headers every pairing request carries: `X-Apple-HKP: 3` picks the
/// code-based exchange apart from the transient one, and the User-Agent is what
/// a macOS receiver answers at all.
fn pairing_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("Connection", "keep-alive".to_string()),
        ("X-Apple-HKP", "3".to_string()),
    ]
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_target(false)
        .init();

    let mut arguments = std::env::args().skip(1);
    let addr = arguments.next().unwrap_or_else(|| "192.168.0.109:7000".to_string());
    let code_file = arguments
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(default_code_file);
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse::<u16>().expect("port")))
        .expect("host:port");
    let device_id = format!("{host}:{port}:airplay");

    if let Err(error) = run(&host, port, &device_id, &code_file) {
        eprintln!("pairing failed: {error:#}");
        std::process::exit(1);
    }
}

fn default_code_file() -> PathBuf {
    let temp = std::env::var("TEMP")
        .or_else(|_| std::env::var("TMP"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(temp).join("aerosend-code.txt")
}

fn run(host: &str, port: u16, device_id: &str, code_file: &PathBuf) -> Result<()> {
    std::fs::remove_file(code_file).ok();
    let mut control = Control::connect(host, port).context("connect to the receiver")?;
    let headers = pairing_headers();

    // Not every receiver shows its code on this request. A macOS receiver with
    // the AirPlay 2 dialog answers 400 and only puts the four digits on screen
    // once M1 arrives, so a refusal here is a variation, not a failure.
    match control.http("POST", "/pair-pin-start", &headers, &[]) {
        Ok(response) if (200..300).contains(&response.status) => {}
        Ok(response) => println!("PIN_START_SKIPPED /pair-pin-start answered {}", response.status),
        Err(error) => println!("PIN_START_SKIPPED /pair-pin-start failed: {error:#}"),
    }

    let mut setup = PairSetup::start();
    let response = control        .http("POST", "/pair-setup", &headers, &setup.m1())
        .context("pairing M1")?;
    response.ok("pairing M1")?;
    let m2 = Tlv8::decode(&response.body).context("the receiver's M1 reply is not TLV8")?;
    if let Some(code) = m2.error() {
        bail!("the receiver refused M1 with TLV error {code}");
    }

    println!("CODE_REQUESTED 看 {host} 的屏幕，把四位码写进 {}", code_file.display());
    let code = wait_for_code(code_file)?;
    println!("CODE_READ {code}");

    let m3 = setup
        .m3(&response.body, &code)
        .context("pairing M3 (wrong code?)")?;
    let response = control
        .http("POST", "/pair-setup", &headers, &m3)
        .context("send pairing M3")?;
    response.ok("pairing M3")?;
    let m4 = Tlv8::decode(&response.body).context("the receiver's M3 reply is not TLV8")?;
    if let Some(code) = m4.error() {
        bail!("the receiver refused the code with TLV error {code}");
    }

    let m5 = setup
        .m5(&response.body, "AeroSend")
        .context("pairing M5")?;
    let response = control
        .http("POST", "/pair-setup", &headers, &m5)
        .context("send pairing M5")?;
    response.ok("pairing M5")?;

    let mut credentials = setup
        .credentials(&response.body)
        .context("read the pairing credentials")?;
    credentials.password = Some(code.clone());

    let appdata = std::env::var("APPDATA").context("APPDATA is not set")?;
    let dir = PathBuf::from(appdata).join("com.aerosend.app");
    std::fs::create_dir_all(&dir).context("create the app config directory")?;
    let store = PairStore::new(&dir);
    store.put(device_id, "headless", &credentials)?;
    println!(
        "PAIRED {device_id}（配对码已保存到 {}，投屏会自动使用）",
        store.path().display()
    );
    Ok(())
}

/// Waits for the person at the receiver to hand the code over, because a pairing
/// is allowed once and the connection that asked for it has to stay open.
fn wait_for_code(code_file: &PathBuf) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(code_file) {
            let code: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
            if code.len() == 4 {
                std::fs::remove_file(code_file).ok();
                return Ok(code);
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    bail!("没等到配对码（300 秒内写入 {}）", code_file.display())
}
