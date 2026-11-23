//! Ask a receiver, read-only, which protocol legs it actually implements.
//!
//! ```text
//! cargo run --release --example dialect_probe -- 192.168.0.37:52266
//! ```
//!
//! Every session rung this sender has costs the receiver a real session, and on
//! 乐播投屏 that costs a restart of its AirPlay service — so the ladder is not the
//! place to find out what a receiver supports. The questions below create no
//! session and stream no media: they are the ones whose answers *define* the
//! dialect (an AirPlay 2 stack answers `/feedback` and `/server-dinfo`; a FairPlay
//! receiver answers the select with a certificate it can be asked again for), so
//! one run over them says which legs are worth opening at all.
//!
//! The full body of each answer is printed, not a length: a certificate that
//! differs from the last session's is a different receiver from one that keeps
//! its identity, and only the bytes tell them apart.

use aerosend::airplay::control::{Control, Response};
use aerosend::airplay::fpsap;
use aerosend::airplay::pairing::{self, PairVerify};
use aerosend::airplay::plist::Plist;

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn headers_of(response: &Response) -> String {
    response
        .headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// One request on its own connection, with the whole answer printed.
///
/// A separate connection per question is what makes the fp-setup lines below
/// comparable: a receiver that reuses one handshake state would answer the same
/// certificate twice for the wrong reason.
fn ask(
    host: &str,
    port: u16,
    label: &str,
    framing: &str,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Option<Response> {
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("{label:<26} 连接失败: {error:#}");
            return None;
        }
    };
    let sent = if framing == "rtsp" {
        control.rtsp(method, path, headers, body)
    } else {
        control.http(method, path, headers, body)
    };
    match sent {
        Ok(response) => {
            println!(
                "{label:<26} {} {} len={}",
                response.status,
                response.reason,
                response.body.len()
            );
            println!("{label:<26}   头 {}", headers_of(&response));
            if !response.body.is_empty() {
                println!("{label:<26}   体 {}", hex(&response.body));
                if let Some(text) = printable(&response.body) {
                    println!("{label:<26}   文 {text}");
                }
            }
            Some(response)
        }
        Err(error) => {
            println!("{label:<26} ERROR {error:#}");
            None
        }
    }
}

/// A body that is really XML or plain text, which `/server-dinfo` and a
/// misbehaving plist reply both are, printed so a human can read the answer.
fn printable(body: &[u8]) -> Option<String> {
    let looks_text = body
        .iter()
        .take(64)
        .filter(|b| b.is_ascii_graphic() || b.is_ascii_whitespace())
        .count();
    if body.len() < 4096 && looks_text * 4 >= body.len() * 3 {
        String::from_utf8(body.to_vec()).ok()
    } else {
        None
    }
}

/// Print the parts of a `/info` or `/feedback` plist that pick a dialect.
///
/// The keys are walked one level deep on purpose: an AirPlay 2 receiver puts
/// what it supports inside `displays[]` and `protocols{}`, and a flat dump of
/// the top-level dictionary is exactly where those hide.
fn describe(label: &str, body: &[u8]) {
    let Some(plist) = Plist::parse(body).ok() else {
        return;
    };
    println!("{label} 解析:");
    walk("", &plist, 0);
}

fn walk(path: &str, value: &Plist, depth: u32) {
    match value {
        Plist::Dict(map) => {
            for (key, item) in map {
                walk(&format!("{path}.{key}"), item, depth + 1);
            }
        }
        Plist::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                walk(&format!("{path}[{i}]"), item, depth + 1);
            }
        }
        other if !path.is_empty() => println!("  {path:<44} {}", summarize(other)),
        _ => {}
    }
}

fn summarize(value: &Plist) -> String {
    match value {
        Plist::Integer(n) => format!("{n} ({n:#x})"),
        Plist::Bool(b) => b.to_string(),
        Plist::String(s) => format!("{s:?}"),
        Plist::Data(bytes) => {
            let shown: Vec<String> = bytes.iter().take(96).map(|b| format!("{b:02x}")).collect();
            format!("{} 字节 {}", bytes.len(), shown.join(" "))
        }
        Plist::Array(items) => format!("[{} 项]", items.len()),
        Plist::Dict(map) => format!("{{{} 键}}", map.len()),
        other => format!("{other:?}"),
    }
}

/// The pairing exchange walked all the way through, and what its signature says.
///
/// A receiver that signs M2 with the identity it published runs a real pairing
/// stack: it knows who is on the other end of the connection, and a session it
/// considers unauthenticated is a session it can refuse with an auth error no
/// amount of stream description fixes. A receiver whose published key does not
/// produce the signature it sends publishes that key as decoration, which is the
/// shape of the casting suites that answer pair-verify and then gate only on the
/// exchange having finished. The two answers imply different next requests, so
/// this is the question a ladder cannot afford to guess — and it is a signature
/// check, so it needs no screen and creates no session.
fn pair_verify_round(host: &str, port: u16, ua: &str) {
    let label = "pair-verify 走完全程";
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("{label} 连接失败: {error:#}");
            return;
        }
    };
    let headers = [
        ("User-Agent", ua.to_string()),
        ("Content-Type", "application/octet-stream".to_string()),
    ];
    let info = match control.http("GET", "/info", &[("User-Agent", ua.to_string())], &[]) {
        Ok(info) => info,
        Err(error) => {
            println!("{label} 问不到 /info，拿不到它公布的身份: {error:#}");
            return;
        }
    };
    let Some(identity) = Plist::parse(&info.body)
        .ok()
        .and_then(|advert| {
            advert
                .get("pk")
                .and_then(|pk| pk.as_data())
                .filter(|bytes| bytes.len() == 32)
                .map(|bytes| {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(bytes);
                    key
                })
        })
    else {
        println!("{label} 它没有在 /info 里公布 32 字节身份，验签无从问起");
        return;
    };
    let mut verify = PairVerify::start();
    let reply = match control.http("POST", "/pair-verify", &headers, &verify.challenge()) {
        Ok(reply) => reply,
        Err(error) => {
            println!("{label} M1 没有答复: {error:#}");
            return;
        }
    };
    println!(
        "{label} M1 答 {} {}（{} 字节）",
        reply.status,
        reply.reason,
        reply.body.len()
    );
    if reply.status != 200 || !pairing::answers_pair_verify(&reply.body) {
        println!("{label}   这不是 pair-verify 的答复：它不跑认证交换");
        return;
    }
    // `finish` is the verification, so its error is the verdict rather than a
    // failure to reach the receiver. The exchange still gets completed either
    // way: a receiver that gates on completion answers nothing after an
    // abandoned one, and the run that follows would report a dead service.
    let m3 = match verify.finish(&reply.body, &identity) {
        Ok(m3) => {
            println!(
                "{label}   验签通过：这个签名正是它 /info 里那把密钥签的——它跑真配对栈，\
                 会把会话分成已认证与未认证两种"
            );
            m3
        }
        Err(error) => {
            println!(
                "{label}   验签失败（{error:#}）：它播报的密钥签不出它发回的签名——那把密钥是装饰，\
                 它最多只能 gate 在「交换有没有走完」上"
            );
            match verify.finish_trusting(&reply.body, &identity) {
                Ok(m3) => m3,
                Err(error) => {
                    println!("{label}   自己这半程也建不出来: {error:#}");
                    return;
                }
            }
        }
    };
    match control.http("POST", "/pair-verify", &headers, &m3) {
        Ok(final_) => println!(
            "{label} M3 答 {} {}（{} 字节）",
            final_.status,
            final_.reason,
            final_.body.len()
        ),
        Err(error) => println!("{label} M3 没有答复: {error:#}"),
    }
}

/// One FairPlay exchange, on one connection, and what its two answers say.
///
/// The select's certificate is the identity question: a receiver answering with
/// one of the four factory constants is inside the shared-SAP exchange this
/// sender can compute, and one answering with a body of its own has to be judged
/// by what it does with the key message instead — which is why the same select is
/// asked twice, on two connections: a body that changes every time is not an
/// identity at all.
///
/// The key message is asked as the completeness question, not as a verdict: does
/// this receiver take a genuine 164-byte M3 at all. Its *answer* decides nothing.
/// Every implementation of the M4 reply — including this project's own receiver,
/// which mirrors green (`receiver/airplay/session.rs` builds it as the type-4
/// header plus `M3[144..164]`) — echoes our last 20 bytes, because that is what
/// the M4 *is*. So an echo is consistent with a receiver that holds the same
/// session key as us and with one that runs nothing, and only the screen tells
/// them apart; what the probe can honestly report is the length and the bytes.
fn fairplay_round(host: &str, port: u16, ua: &str, framing: &str, tag: &str) -> Option<Vec<u8>> {
    let m1 = fpsap::m1().ok()?;
    let refs = [
        ("User-Agent", ua.to_string()),
        ("Content-Type", "application/octet-stream".to_string()),
    ];
    let mut control = match Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("{tag} 连接失败: {error:#}");
            return None;
        }
    };
    let select = if framing == "rtsp" {
        control.rtsp("POST", "/fp-setup", &refs, &m1)
    } else {
        control.http("POST", "/fp-setup", &refs, &m1)
    };
    let select = match select {
        Ok(select) => select,
        Err(error) => {
            println!("{tag} select 失败: {error:#}");
            return None;
        }
    };
    println!(
        "{tag} select {} {} 正文 {} 字节",
        select.status,
        select.reason,
        select.body.len()
    );
    if !select.body.is_empty() {
        println!("{tag}   M2 {}", hex(&select.body));
    }
    let m3 = match fpsap::m3(&select.body) {
        Ok(m3) if m3.len() == 164 => m3,
        Ok(m3) => {
            println!("{tag} helper 为这条 M2 生成的是 {} 字节，不是 M3", m3.len());
            return Some(select.body);
        }
        Err(error) => {
            println!("{tag} 无法为这条 M2 生成 M3: {error:#}");
            return Some(select.body);
        }
    };
    let answered = if framing == "rtsp" {
        control.rtsp("POST", "/fp-setup", &refs, &m3)
    } else {
        control.http("POST", "/fp-setup", &refs, &m3)
    };
    match answered {
        Ok(key) => {
            println!(
                "{tag} key message {} {} 正文 {} 字节",
                key.status,
                key.reason,
                key.body.len()
            );
            if !key.body.is_empty() {
                println!("{tag}   M4 {}", hex(&key.body));
            }
            let echoed = key.body.get(12..32) == m3.get(144..164);
            println!(
                "{tag}   M4 尾部{}我们 M3[144..164]；{}",
                if echoed { "逐字节等于" } else { "不等于" },
                if echoed {
                    "这正是本项目接收端（画面正常）的做法，回显本身不说明它跑没跑状态机"
                } else {
                    "它回了别的字节，状态机的问题同样要靠画面判"
                }
            );
        }
        Err(error) => println!("{tag} key message 失败: {error:#}"),
    }
    Some(select.body)
}

fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "192.168.0.37:52266".to_string());
    let (host, port) = addr.rsplit_once(':').expect("want host:port");
    let port: u16 = port.parse().expect("port is a number");
    let ua = "AirPlay/347.1".to_string();
    let plist_ctype = "application/x-apple-binary-plist".to_string();

    println!("=== {host}:{port} 只读方言探测 ===");

    ask(
        host,
        port,
        "OPTIONS * (rtsp)",
        "rtsp",
        "OPTIONS",
        "*",
        &[("User-Agent", ua.clone()), ("CSeq", "1".to_string())],
        &[],
    );
    let info = ask(
        host,
        port,
        "GET /info (http)",
        "http",
        "GET",
        "/info",
        &[
            ("User-Agent", ua.clone()),
            ("Accept", plist_ctype.clone()),
            ("Connection", "keep-alive".to_string()),
        ],
        &[],
    );
    if let Some(info) = &info {
        describe("GET /info", &info.body);
    }

    // The AirPlay 2 self-report. A stack with AirPlay 2 in it answers both; a
    // module that only advertises `vv=2` to appear in Apple's device list does
    // not, and that is the difference between opening an HAP session and not.
    let dinfo = ask(
        host,
        port,
        "GET /server-dinfo (rtsp)",
        "rtsp",
        "GET",
        "/server-dinfo",
        &[("User-Agent", ua.clone()), ("CSeq", "2".to_string())],
        &[],
    );
    if let Some(dinfo) = dinfo.filter(|r| r.status == 200) {
        if let Some(text) = printable(&dinfo.body) {
            println!("/server-dinfo 正文:\n{text}");
        }
    }
    ask(
        host,
        port,
        "GET /server-dinfo (http)",
        "http",
        "GET",
        "/server-dinfo",
        &[("User-Agent", ua.clone())],
        &[],
    );

    // The real AirPlay 2 capability question: `q=2` asks for the receiver's
    // feature dictionary.
    let feedback = Plist::dict().set("q", 2i64).to_bytes();
    let answered = ask(
        host,
        port,
        "POST /feedback (rtsp)",
        "rtsp",
        "POST",
        "/feedback",
        &[
            ("User-Agent", ua.clone()),
            ("CSeq", "3".to_string()),
            ("Content-Type", plist_ctype.clone()),
        ],
        &feedback,
    );
    if let Some(answered) = &answered.filter(|r| r.status == 200) {
        describe("POST /feedback", &answered.body);
    }

    ask(
        host,
        port,
        "GET /statistics (rtsp)",
        "rtsp",
        "GET",
        "/statistics",
        &[("User-Agent", ua.clone()), ("CSeq", "4".to_string())],
        &[],
    );

    // The pairing identity, walked all the way through. A `200` whose TLV carries
    // a signature that verifies against the key the receiver published says the
    // receiver runs a real pairing stack; a signature its own published key does
    // not produce says the key is a decoration. That distinction is the answer to
    // "why does this receiver refuse a SETUP it answered to another build's",
    // because a receiver that authenticates refuses an unauthenticated session —
    // and the refusal is a status code, so the question needs no screen.
    pair_verify_round(host, port, &ua);

    // Four exchanges: twice per framing, since which framing a receiver answers
    // `fp-setup` in is itself one of the dialect axes (PigeonCast answers 200 with
    // nothing in HTTP and keeps its real behaviour in the RTSP frame).
    let mut seen = Vec::new();
    for framing in ["http", "rtsp"] {
        for round in 1..=2 {
            let tag = format!("fp-setup {framing} #{round}");
            if let Some(cert) = fairplay_round(host, port, &ua, framing, &tag) {
                seen.push((framing.to_string(), cert));
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    for framing in ["http", "rtsp"] {
        let bodies: Vec<&Vec<u8>> = seen
            .iter()
            .filter(|(where_seen, _)| where_seen == framing)
            .map(|(_, cert)| cert)
            .collect();
        match bodies.as_slice() {
            [first, second] if !first.is_empty() => println!(
                "{framing} 封装下两次 select 的证书{}（各 {} 字节）",
                if first == second { "相同" } else { "不同" },
                first.len()
            ),
            [first, _] => println!("{framing} 封装下 select 答了空正文（{} 字节）", first.len()),
            _ => println!("{framing} 封装下没问到 select"),
        }
    }
}
