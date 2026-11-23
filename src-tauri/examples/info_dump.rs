//! Print what a receiver says about its own state, from an unauthenticated
//! `GET /info`.
//!
//! ```text
//! cargo run --example info_dump -- 192.168.0.109:7000
//! ```
//!
//! `statusFlags` is the field this exists for: it is the receiver's own report of
//! whether something is already on screen, so a session that stalls behind a
//! previous one is visible before the sender pays for a handshake. The rest of
//! the reply is printed as-is because a receiver's features and capabilities are
//! what decide which request shapes can work against it.

use aerosend::airplay::control::Control;
use aerosend::airplay::plist::Plist;

/// The /info keys that describe state rather than capability.
const STATE: [&str; 5] = [
    "statusFlags",
    "screenDemoMode",
    "canRecordScreenStream",
    "hasUDPMirroringSupport",
    "deviceVersion",
];

fn show(label: &str, value: Option<&Plist>) {
    match value {
        Some(Plist::Integer(number)) => println!("{label:<26} {number:#x} ({number})"),
        Some(Plist::Bool(yes)) => println!("{label:<26} {yes}"),
        Some(Plist::String(text)) => println!("{label:<26} {text:?}"),
        Some(Plist::Array(items)) => println!("{label:<26} {} item(s)", items.len()),
        Some(_) => println!("{label:<26} (present)"),
        None => println!("{label:<26} (absent)"),
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let addr = arguments
        .next()
        .unwrap_or_else(|| "192.168.0.109:7000".to_string());
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");

    let mut control = Control::connect(&host, port).expect("connect");
    let response = control
        .http(
            "GET",
            "/info",
            &[
                // Some third-party modules only describe themselves to a request
                // that asks for their own reply format; measured on 当贝投屏I7,
                // whose AirPlay port answered nothing without this header.
                ("Accept", "application/x-apple-binary-plist".to_string()),
                ("User-Agent", "AirPlay/320.20".to_string()),
                ("Connection", "keep-alive".to_string()),
            ],
            &[],
        )
        .expect("GET /info");
    println!("{host}:{port} answered http {} {}", response.status, response.reason);
    let described = !response.body.is_empty();
    let response = if described {
        response
    } else {
        // PigeonCast answers every HTTP request `200 OK, Content-Length: 0` and
        // puts the real reply behind the RTSP framing of the same question:
        // `GET /info RTSP/1.0` returned a 1210-byte plist on 127.0.0.1:7000.
        // An empty HTTP body therefore says nothing about the receiver — ask
        // again the way an RTSP-dialect receiver hears it.
        println!("http body was empty; asking the same question as RTSP");
        control
            .rtsp(
                "GET",
                "/info",
                &[("User-Agent", "AirPlay/320.20".to_string())],
                &[],
            )
            .expect("GET /info RTSP/1.0")
    };
    println!("{host}:{port} answered with {} body byte(s)", response.body.len());
    let info = response.plist("GET /info").expect("a plist body");
    for key in STATE {
        show(key, info.get(key));
    }
    // The identity keys are what tell one receiver app from another when the
    // port says yes but the picture stays black: model, name and features come
    // from the application answering, not from what mDNS claimed about it.
    if let Some(map) = info.as_dict() {
        println!("--- every key in the reply ---");
        for (key, value) in map {
            show(key, Some(value));
        }
    }
}
