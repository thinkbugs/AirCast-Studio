//! Ask a real receiver, one step at a time, what it will accept.
//!
//! ```text
//! cargo run --release --example receiver_probe -- 192.168.0.109:7000
//! ```
//!
//! Each line is one request this sender actually makes, so a refusal names the
//! step that has to change rather than the session as a whole. The last lines
//! shape the same requests like an Apple client would: if those also say 403,
//! the receiver is refusing the *device*, not the message.

use aerosend::airplay::control::{Control, Response};
use aerosend::airplay::pairing::PairVerify;
use aerosend::airplay::plist::Plist;
use std::time::{Duration, Instant};

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(48)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn show(label: &str, result: anyhow::Result<Response>) {
    match result {
        Ok(response) => println!(
            "{label:<30} {} {}  len={} body={}",
            response.status,
            response.reason,
            response.body.len(),
            hex(&response.body)
        ),
        Err(error) => println!("{label:<30} ERROR {error:#}"),
    }
}

/// Walk a TLV8 body the way the pairing spec frames it: one byte type and one
/// byte length, with a value longer than 255 bytes repeated under the same type
/// (the 0xFF length is a full chunk, not a longer-length marker).
/// Turns "403 with 0 bytes" versus "200 with salt + public key" into something
/// readable instead of a wall of hex.
fn tlv_dump(body: &[u8]) -> String {
    const NAMES: &[(u8, &str)] = &[
        (0x00, "方法"),
        (0x01, "标识"),
        (0x02, "盐"),
        (0x03, "公钥"),
        (0x04, "证明"),
        (0x05, "加密数据"),
        (0x06, "序列"),
        (0x07, "错误"),
        (0x08, "退避"),
        (0x0a, "签名"),
        (0x11, "名称"),
        (0x13, "标志"),
    ];
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 2 <= body.len() {
        let kind = body[i];
        let len = body[i + 1] as usize;
        let value = i + 2;
        if value + len > body.len() {
            out.push(format!("t{kind:02x}(长度超出 body)"));
            break;
        }
        let name = NAMES
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, n)| *n)
            .unwrap_or("?");
        out.push(format!("t{kind:02x}{name}={len}B"));
        i = value + len;
    }
    if out.is_empty() { "(不是 TLV8)".to_string() } else { out.join(" ") }
}

fn show_pair_setup(label: &str, result: anyhow::Result<Response>) {
    match result {
        Ok(response) => println!(
            "{label:<30} {} {}  len={} [{}]",
            response.status,
            response.reason,
            response.body.len(),
            tlv_dump(&response.body)
        ),
        Err(error) => println!("{label:<30} ERROR {error:#}"),
    }
}

/// The same, with every response header. A receiver that is willing to pair but
/// wants something first says so in a header (`WWW-Authenticate`, a
/// `Back-Off`), and a header dump is the only way to see that.
fn show_pair_setup_verbose(label: &str, took: Duration, result: anyhow::Result<Response>) {
    match result {
        Ok(response) => {
            println!(
                "{label:<34} {} {}  len={} [{}]  用时 {}ms",
                response.status,
                response.reason,
                response.body.len(),
                tlv_dump(&response.body),
                took.as_millis()
            );
            for (name, value) in &response.headers {
                println!("{label:<34}   | {name}: {value}");
            }
        }
        Err(error) => println!("{label:<34} ERROR {error:#}（{}ms）", took.as_millis()),
    }
}

fn refs_of(headers: &[(String, String)]) -> Vec<(&str, String)> {
    headers.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

/// One request, its own connection, and how long the receiver took to answer.
///
/// The separate connection matters: a sender with a session already open is not
/// something a real client does, so if the receiver only services one control
/// connection at a time, sharing one would blame the *request* for a wait that
/// the second connection caused.
fn one_shot(
    host: &str,
    port: u16,
    label: &str,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) {
    let started = Instant::now();
    match Control::connect(host, port) {
        Ok(mut control) => {
            show_pair_setup_verbose(label, started.elapsed(), control.http(method, path, &refs_of(headers), body))
        }
        Err(error) => println!("{label:<34} ERROR connect: {error:#}"),
    }
}

/// The pairing handshake as an Apple client runs it: ask the receiver to show a
/// code, then send M1 on the same connection. `X-Apple-HKP` selects the flavour
/// — 3 is the pairing with the code the user reads off the screen, 4 is the
/// transient one that needs no code.
fn pairing_probes(host: &str, port: u16) {
    let octet = "application/octet-stream".to_string();
    let apple_ua = "AirPlay/320.20".to_string();
    let m1 = [0x00u8, 0x01, 0x00, 0x06, 0x01, 0x01];
    let m1_transient = [0x00u8, 0x01, 0x00, 0x06, 0x01, 0x01, 0x13, 0x01, 0x10];

    let headers = |hkp: &str| {
        vec![
            ("User-Agent".to_string(), apple_ua.clone()),
            ("Connection".to_string(), "keep-alive".to_string()),
            ("X-Apple-HKP".to_string(), hkp.to_string()),
            ("Content-Type".to_string(), octet.clone()),
        ]
    };

    // The anchor: a lone fresh connection has to be answered for the three
    // probes below to mean anything. It is asked with the reply format the
    // sender asks with, because a module that only answers that form (measured
    // on 当贝投屏I7) would otherwise read as a dead port.
    one_shot(
        host,
        port,
        "GET /info（单独连接）",
        "GET",
        "/info",
        &[
            (
                "Accept".to_string(),
                "application/x-apple-binary-plist".to_string(),
            ),
            ("User-Agent".to_string(), apple_ua.clone()),
        ],
        &[],
    );

    // Apple's order on one connection: the code goes up on screen at
    // /pair-pin-start, and /pair-setup only becomes answerable after that.
    println!("--- 全配对：同一条连接上 /pair-pin-start 后接 M1（X-Apple-HKP: 3）");
    let h3 = headers("3");
    let h3_refs = refs_of(&h3);
    if let Ok(mut control) = Control::connect(host, port) {
        let started = Instant::now();
        show_pair_setup_verbose(
            "POST /pair-pin-start",
            started.elapsed(),
            control.http("POST", "/pair-pin-start", &h3_refs, &[]),
        );
        let started = Instant::now();
        show_pair_setup_verbose(
            "POST /pair-setup M1",
            started.elapsed(),
            control.http("POST", "/pair-setup", &h3_refs, &m1),
        );
    }

    one_shot(
        host,
        port,
        "POST /pair-pin-start（单独）",
        "POST",
        "/pair-pin-start",
        &headers("3"),
        &[],
    );
    one_shot(
        host,
        port,
        "POST /pair-setup M1 HKP3",
        "POST",
        "/pair-setup",
        &headers("3"),
        &m1,
    );
    one_shot(
        host,
        port,
        "POST /pair-setup M1 HKP4 临时",
        "POST",
        "/pair-setup",
        &headers("4"),
        &m1_transient,
    );
}

fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:5000".to_string());
    let (host, port) = addr.rsplit_once(':').expect("want host:port");
    let port: u16 = port.parse().expect("port is a number");

    // Asking to be paired first: a receiver that has a password will not answer
    // any of the session requests until this handshake has been run, and every
    // one of them hangs or 403s the same way, so the pairing probes are the only
    // ones that can change the verdict.
    pairing_probes(host, port);

    println!("--- 会话请求（本发送端今天的顺序）");
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("连接失败: {error:#}");
            return;
        }
    };
    let ua = || "AeroSend/1.0".to_string();
    let octet = || "application/octet-stream".to_string();

    show(
        "GET /info",
        control.http(
            "GET",
            "/info",
            &[
                ("Accept", "application/x-apple-binary-plist".to_string()),
                ("User-Agent", ua()),
            ],
            &[],
        ),
    );
    // The same request with the header taken back: on a module that only
    // answers its own reply format this is the difference between a live
    // service and one that looks dead, so the two forms are shown side by side.
    show(
        "GET /info（无 Accept）",
        control.http("GET", "/info", &[("User-Agent", ua())], &[]),
    );

    // What this sender does today to fetch the receiver's ed25519 identity.
    show(
        "POST /pair-setup (empty)",
        control.http("POST", "/pair-setup", &[("Content-Type", octet())], &[]),
    );

    // The request the pairing spec actually frames: Method=0x00 (pair setup)
    // and Sequence=0x01 (M1). An empty POST proves nothing — a receiver is
    // entitled to refuse a body with no TLV in it — so this is the line that
    // says whether the Mac will pair at all. A willing receiver answers 200
    // with a salt (t02) and a 384-byte SRP public key (t03).
    show_pair_setup(
        "POST /pair-setup (M1 TLV)",
        control.http(
            "POST",
            "/pair-setup",
            &[("Content-Type", octet())],
            &[0x00, 0x01, 0x00, 0x06, 0x01, 0x01],
        ),
    );

    show(
        "POST /pair-verify (M1)",
        control.http(
            "POST",
            "/pair-verify",
            &[("Content-Type", octet())],
            &PairVerify::start().challenge(),
        ),
    );

    show(
        "OPTIONS * RTSP",
        control.rtsp("OPTIONS", "*", &[("User-Agent", ua())], &[]),
    );
    show(
        "OPTIONS / RTSP",
        control.rtsp("OPTIONS", "/", &[("User-Agent", ua())], &[]),
    );

    // The same three asks wearing an Apple user agent, and POST /info with the
    // empty binary plist a real sender carries. A 200 here next to a 403 above
    // would mean the receiver filters on the client, not on pairing.
    show(
        "POST /info (plist, Apple UA)",
        control.http(
            "POST",
            "/info",
            &[
                ("User-Agent", "AirPlay/460.1".to_string()),
                ("Content-Type", "application/x-apple-binary-plist".to_string()),
            ],
            &Plist::dict().to_bytes(),
        ),
    );
    show(
        "GET /info (Apple UA)",
        control.http("GET", "/info", &[("User-Agent", "AppleTV6,2/11.1".to_string())], &[]),
    );
    show(
        "POST /pair-verify (Apple UA)",
        control.http(
            "POST",
            "/pair-verify",
            &[
                ("User-Agent", "itunescloudd/780.6.6".to_string()),
                ("Content-Type", octet()),
            ],
            &PairVerify::start().challenge(),
        ),
    );
    show(
        "OPTIONS * (Apple UA)",
        control.rtsp(
            "OPTIONS",
            "*",
            &[("User-Agent", "AirPlay/460.1".to_string())],
            &[],
        ),
    );
}
