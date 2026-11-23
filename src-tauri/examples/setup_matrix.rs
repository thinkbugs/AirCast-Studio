//! Which SETUP body opens a mirror session on a receiver that declines the
//! forms this sender already knew?
//!
//! Every variant runs on its own connection, addressed at the session URI, so a
//! receiver that keeps state per connection compares them fairly.
//!
//! ```text
//! cargo run --release --example setup_matrix -- 192.168.0.37:52266
//! ```

use aerosend::airplay::control::Control;
use aerosend::airplay::plist::Plist;
use anyhow::Result;

fn report(control: &mut Control, uri: &str, label: &str, body: &[u8]) {
    let headers = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("X-Apple-ProtocolVersion", "1".to_string()),
    ];
    match control.rtsp("SETUP", uri, &headers, body) {
        Ok(reply) => {
            let mut named = Vec::new();
            for (name, value) in &reply.headers {
                named.push(format!("{name}: {value}"));
            }
            let parsed = if reply.body.is_empty() {
                "<empty>".to_string()
            } else {
                match Plist::parse(&reply.body) {
                    Ok(plist) => format!("{plist:?}"),
                    Err(_) => format!("{} raw bytes", reply.body.len()),
                }
            };
            println!("{label:<6} -> {} {} body={}", reply.status, reply.reason, parsed);
            if !named.is_empty() {
                println!("        {}", named.join(" | "));
            }
        }
        Err(error) => println!("{label:<6} -> {error:#}"),
    }
}

/// The FairPlay select and key message, exactly as a session sends them before
/// its SETUP. Without this the probe measures a receiver's refusal to be asked
/// out of order.
fn fairplay(control: &mut Control) {
    let headers = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("X-Apple-ET", "32".to_string()),
    ];
    let select = match aerosend::airplay::fpsap::m1() {
        Ok(select) => select,
        Err(error) => {
            println!("fp          -> no select: {error:#}");
            return;
        }
    };
    let response = match control.rtsp("POST", "/fp-setup", &headers, &select) {
        Ok(response) => response,
        Err(error) => {
            println!("fp          -> select: {error:#}");
            return;
        }
    };
    println!(
        "fp          -> select {} {} ({} bytes)",
        response.status,
        response.reason,
        response.body.len()
    );
    let key_message = match aerosend::airplay::fpsap::m3(&response.body) {
        Ok(message) => message,
        Err(error) => {
            println!("fp          -> no M3: {error:#}");
            return;
        }
    };
    match control.rtsp("POST", "/fp-setup", &headers, &key_message) {
        Ok(reply) => println!(
            "fp          -> key message {} {} ({} bytes)",
            reply.status,
            reply.reason,
            reply.body.len()
        ),
        Err(error) => println!("fp          -> key message: {error:#}"),
    }
}

/// The pairing and FairPlay exchanges byte for byte, to tell a genuine reply
/// from a stub.
fn bytes(host: &str, port: u16) {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("connect: {error:#}");
            return;
        }
    };
    let info_headers = [("User-Agent", "AirPlay/320.20".to_string())];
    let identity = match control
        .http("GET", "/info", &info_headers, &[])
        .and_then(|reply| reply.plist("/info"))
    {
        Ok(plist) => plist
            .get("pk")
            .and_then(|value| value.as_data())
            .map(<[u8]>::to_vec),
        Err(error) => {
            println!("/info: {error:#}");
            None
        }
    };
    println!("/info pk: {:?}", identity.as_deref().map(hex));

    let pair_headers = [("Content-Type", "application/octet-stream".to_string())];
    let mut verify = aerosend::airplay::pairing::PairVerify::start();
    match control.http("POST", "/pair-verify", &pair_headers, &verify.challenge()) {
        Ok(reply) => {
            println!("pair-verify M2: {} bytes {}", reply.body.len(), hex(&reply.body));
            let identity = identity
                .as_deref()
                .and_then(|bytes| bytes.try_into().ok())
                .unwrap_or([0u8; 32]);
            match verify.finish(&reply.body, &identity) {
                Ok(body) => println!("pair-verify M3: {} bytes {}", body.len(), hex(&body)),
                Err(error) => println!("pair-verify M3: not built: {error:#}"),
            }
        }
        Err(error) => println!("pair-verify: {error:#}"),
    }

    let fp_headers = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("X-Apple-ET", "32".to_string()),
    ];
    if let Ok(select) = aerosend::airplay::fpsap::m1() {
        if let Ok(reply) = control.rtsp("POST", "/fp-setup", &fp_headers, &select) {
            println!("fp-setup M2: {} bytes {}", reply.body.len(), hex(&reply.body));
            if let Ok(m3) = aerosend::airplay::fpsap::m3(&reply.body) {
                println!("fp-setup M3: {} bytes {}", m3.len(), hex(&m3));
                if let Ok(m4) = control.rtsp("POST", "/fp-setup", &fp_headers, &m3) {
                    println!("fp-setup M4: {} bytes {}", m4.body.len(), hex(&m4.body));
                    println!(
                        "M3 tail the M4 would echo: {}",
                        hex(&m3[m3.len().saturating_sub(20)..])
                    );
                }
            }
        }
    }
}

/// Complete pair-verify even though the reply cannot verify, then ask for the
/// stream: the receiver may gate its mirror session on the exchange, not on the
/// signature.
fn trust(host: &str, port: u16) {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("connect: {error:#}");
            return;
        }
    };
    let info_headers = [("User-Agent", "AirPlay/320.20".to_string())];
    let identity: [u8; 32] = control
        .http("GET", "/info", &info_headers, &[])
        .ok()
        .and_then(|reply| reply.plist("/info").ok())
        .and_then(|plist| plist.get("pk").and_then(|value| value.as_data()).map(<[u8]>::to_vec))
        .and_then(|bytes| bytes.try_into().ok())
        .unwrap_or([0u8; 32]);
    println!("pk {}", hex(&identity));
    let pair_headers = [("Content-Type", "application/octet-stream".to_string())];
    let mut verify = aerosend::airplay::pairing::PairVerify::start();
    match control.http("POST", "/pair-verify", &pair_headers, &verify.challenge()) {
        Ok(reply) => match verify.finish_trusting(&reply.body, &identity) {
            Ok(m3) => match control.http("POST", "/pair-verify", &pair_headers, &m3) {
                Ok(answer) => println!(
                    "pair-verify M3 -> {} {} ({} bytes)",
                    answer.status,
                    answer.reason,
                    answer.body.len()
                ),
                Err(error) => println!("pair-verify M3: {error:#}"),
            },
            Err(error) => println!("pair-verify M3 not built: {error:#}"),
        },
        Err(error) => println!("pair-verify: {error:#}"),
    }

    fairplay(&mut control);
    let uri = format!("rtsp://{host}:{port}/{}", u64::from(rand::random::<u32>()));
    let body = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        )
        .to_bytes();
    report(&mut control, &uri, "trust", &body);
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");
    let uri = format!("rtsp://{host}:{port}/{}", u64::from(rand::random::<u32>()));
    println!("target {uri}");

    if std::env::args().nth(2).as_deref() == Some("bytes") {
        bytes(&host, port);
        return Ok(());
    }
    if std::env::args().nth(2).as_deref() == Some("trust") {
        trust(&host, port);
        return Ok(());
    }

    if let Ok(mut control) = Control::connect(&host, port) {
        let headers = [("User-Agent", "AirPlay/320.20".to_string())];
        if let Ok(reply) = control.http("GET", "/info", &headers, &[]) {
            match Plist::parse(&reply.body) {
                Ok(plist) => println!("/info {plist:?}"),
                Err(error) => println!("/info is not a plist: {error:#}"),
            }
        }
    }

    let ekey: Vec<u8> = (0..72).map(|_| rand::random::<u8>()).collect();
    // The blob an Apple sender puts in `ekey` is not raw key material: it
    // starts with an FPLY header and carries its own lengths, which is what a
    // receiver that validates the handshake reads before it unwraps anything.
    let mut shaped_ekey = vec![0u8; 72];
    shaped_ekey[..4].copy_from_slice(b"FPLY");
    shaped_ekey[4] = 1;
    shaped_ekey[5] = 2;
    shaped_ekey[6] = 1;
    shaped_ekey[8..12].copy_from_slice(&60u32.to_be_bytes());
    for range in [16..32, 36..52, 56..72] {
        for byte in &mut shaped_ekey[range] {
            *byte = rand::random::<u8>();
        }
    }
    shaped_ekey[32..36].copy_from_slice(&16u32.to_be_bytes());
    let eiv: Vec<u8> = (0..16).map(|_| rand::random::<u8>()).collect();

    let keys = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64);
    let identity = Plist::dict()
        .set("deviceID", "AA:BB:CC:DD:EE:FF".to_string())
        .set("model", "iPhone10,3".to_string())
        .set("name", "AeroSend".to_string())
        .set("macAddress", "AA:BB:CC:DD:EE:FF".to_string())
        .set("osName", "iPhone OS".to_string())
        .set("osVersion", "13.5.1".to_string())
        .set("sourceVersion", "420.45".to_string())
        .set("sessionUUID", "F2F647DB-1E87-4AA6-B2AF-AA6CE0BF9D3F".to_string())
        .set("timingProtocol", "NTP".to_string());

    let mut variants: Vec<(&str, Plist)> = Vec::new();
    variants.push(("A", keys.clone()));
    variants.push(("B", keys.clone().merge(identity.clone())));
    variants.push((
        "C",
        keys.clone().set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        ),
    ));
    variants.push((
        "D",
        keys
            .clone()
            .merge(identity.clone())
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("streamConnectionID", 1234567890i64)]),
            ),
    ));
    variants.push((
        "E",
        keys
            .clone()
            .merge(identity.clone())
            .set("et", 32i64)
            .set("ekey", ekey.clone())
            .set("eiv", eiv.clone()),
    ));
    variants.push((
        "F",
        Plist::dict().set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        ),
    ));
    variants.push((
        "G",
        keys
            .clone()
            .merge(identity.clone())
            .set("et", 32i64)
            .set("ekey", ekey.clone())
            .set("eiv", eiv.clone())
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("streamConnectionID", 1234567890i64)]),
            ),
    ));

    variants.push((
        "H",
        keys
            .clone()
            .set("et", 32i64)
            .set("ekey", shaped_ekey.clone())
            .set("eiv", eiv.clone())
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("streamConnectionID", 1234567890i64)]),
            ),
    ));
    variants.push((
        "I",
        keys
            .clone()
            .merge(identity.clone())
            .set("et", 32i64)
            .set("ekey", shaped_ekey.clone())
            .set("eiv", eiv.clone())
            .set(
                "streams",
                Plist::Array(vec![Plist::dict()
                    .set("type", 110i64)
                    .set("streamConnectionID", 1234567890i64)]),
            ),
    ));

    for (label, body) in variants {
        let mut control = match Control::connect(&host, port) {
            Ok(control) => control,
            Err(error) => {
                println!("{label:<6} -> connect: {error:#}");
                continue;
            }
        };
        let body = body.to_bytes();
        println!("--- {label} ({} bytes) ---", body.len());
        fairplay(&mut control);
        report(&mut control, &uri, label, &body);
    }
    Ok(())
}
