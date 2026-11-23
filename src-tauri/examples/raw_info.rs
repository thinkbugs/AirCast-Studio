//! Print what a receiver reports about its own state, raw.
//!
//! `GET /info` replies are binary plists, and a full dump of every key answers
//! the questions a sender has before it picks a dialect: is mirroring advertised
//! at all, what geometry does the receiver claim, and is the pairing identity a
//! stable key it will verify or a fresh one it prints per launch.
//!
//! ```text
//! cargo run --release --example raw_info -- 192.168.0.37:52266
//! ```

use aerosend::airplay::control::Control;
use aerosend::airplay::plist::Plist;

fn show(path: &str, value: &Plist) {
    match value {
        Plist::Integer(n) => println!("{path:<38} {n} ({n:#x})"),
        Plist::Bool(b) => println!("{path:<38} {b}"),
        Plist::String(s) => println!("{path:<38} {s:?}"),
        Plist::Data(bytes) => println!("{path:<38} {} bytes: {}", bytes.len(), hex(bytes)),
        Plist::Real(x) => println!("{path:<38} {x}"),
        Plist::Uid(id) => println!("{path:<38} uid {id}"),
        Plist::Null => println!("{path:<38} <null>"),
        Plist::Array(items) => {
            println!("{path:<38} [{} items]", items.len());
            for (i, item) in items.iter().enumerate() {
                show(&format!("{path}[{i}]"), item);
            }
        }
        Plist::Dict(map) => {
            println!("{path:<38} {{}}");
            for (k, v) in map {
                show(&format!("{path}.{k}"), v);
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .chunks(16)
        .map(|c| c.join(" "))
        .collect::<Vec<_>>()
        .join("\n                                         ")
}

fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".into());
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse::<u16>().expect("port")))
        .expect("host:port");
    let mut control = match Control::connect(&host, port) {
        Ok(control) => control,
        Err(error) => {
            eprintln!("connect failed: {error:#}");
            return;
        }
    };
    let response = match control.http(
        "GET",
        "/info",
        &[
            ("Accept", "application/x-apple-binary-plist".to_string()),
            ("User-Agent", "AirPlay/320.20".to_string()),
            ("Connection", "keep-alive".to_string()),
        ],
        &[],
    ) {
        Ok(response) => response,
        Err(error) => {
            eprintln!("GET /info failed: {error:#}");
            return;
        }
    };
    println!("http {} {}", response.status, response.reason);
    for (k, v) in &response.headers {
        println!("  header {k}: {v}");
    }
    match response.plist("GET /info") {
        Ok(plist) => show("info", &plist),
        Err(error) => println!("  body is not a plist: {error}"),
    }
    // The same question in the RTSP framing, because a receiver that answers
    // HTTP with an empty body has been measured putting its reply there.
    match control.rtsp(
        "GET",
        "/info",
        &[("Accept", "application/x-apple-binary-plist".to_string())],
        &[],
    ) {
        Ok(response) => {
            println!("rtsp GET /info -> {} ({} bytes)", response.status, response.body.len());
            if let Ok(plist) = response.plist("rtsp GET /info") {
                show("rtsp-info", &plist);
            }
        }
        Err(error) => println!("rtsp GET /info: {error:#}"),
    }
}
