//! Which framing a receiver takes its session requests in, and what it says
//! back. Run against a receiver whose HTTP layer answers nothing:
//!
//! ```text
//! cargo run --release --example setup_dialect -- 127.0.0.1:7000
//! ```
//!
//! A third-party module can put its whole protocol behind one framing and leave
//! the other as a stub that replies `200 OK` with no body. PigeonCast was
//! measured doing exactly that on 2026-11-05: every HTTP request answered empty,
//! while `GET /info RTSP/1.0` returned its real advert. Which framing each of
//! the session requests answers in is what decides whether a session can be
//! opened at all, so this asks each request both ways and prints the sizes.

use aerosend::airplay::control::Control;
use aerosend::airplay::fpsap;
use aerosend::airplay::plist::Plist;

fn report(control: &mut Control, framing: &str, method: &str, path: &str, body: &[u8]) {
    let headers = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let response = match framing {
        "http" => control.http(method, path, &headers, body),
        _ => control.rtsp(method, path, &headers, body),
    };
    match response {
        Ok(reply) => {
            let described = if reply.body.is_empty() {
                String::new()
            } else {
                match Plist::parse(&reply.body) {
                    Ok(plist) => {
                        let keys: Vec<String> = plist
                            .as_dict()
                            .map(|map| map.iter().map(|(k, _)| k.clone()).collect())
                            .unwrap_or_default();
                        let raw = if reply.body.len() <= 64 {
                            format!(" raw={:?}", &reply.body)
                        } else {
                            String::new()
                        };
                        format!(" plist keys: {keys:?}{raw}")
                    }
                    Err(_) => format!(" bytes {:?}", &reply.body[..reply.body.len().min(16)]),
                }
            };
            println!(
                "{framing:<5} {method:<6} {path:<26} -> {} {} body={} {described}",
                reply.status,
                reply.reason,
                reply.body.len()
            );
            for (name, value) in &reply.headers {
                if !matches!(
                    name.as_str(),
                    "Content-Length" | "Content-Type" | "Client-Info" | "CSeq"
                ) {
                    println!("        {name}: {value}");
                }
            }
        }
        Err(error) => println!("{framing:<5} {method:<6} {path:<12} -> {error}"),
    }
}

fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");
    let mut control = Control::connect(&host, port).expect("connect");

    let select = fpsap::m1().expect("canonical FairPlay select");
    println!("FairPlay select is {} bytes", select.len());

    println!("--- /info ---");
    report(&mut control, "http", "GET", "/info", &[]);
    report(&mut control, "rtsp", "GET", "/info", &[]);

    println!("--- /fp-setup (FairPlay select) ---");
    let headers = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    for framing in ["http", "rtsp"] {
        let reply = if framing == "http" {
            control.http("POST", "/fp-setup", &headers, &select)
        } else {
            control.rtsp("POST", "/fp-setup", &headers, &select)
        };
        match reply {
            Ok(r) => println!(
                "{framing:<5} POST /fp-setup -> {} {} body={} bytes",
                r.status,
                r.reason,
                r.body.len()
            ),
            Err(e) => println!("{framing:<5} POST /fp-setup -> {e}"),
        }
    }

    println!("--- session SETUP ---");
    let stream_body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        )
        .to_bytes();
    let which = std::env::var("AEROSEND_CAPS_SETUP").unwrap_or_else(|_| "both".to_string());
    match which.as_str() {
        "http" => report(&mut control, "http", "POST", "/setup", &stream_body),
        "rtsp" => report(&mut control, "rtsp", "SETUP", "*", &stream_body),
        "uri" => report(
            &mut control,
            "rtsp",
            "SETUP",
            &format!("rtsp://{host}:{port}/1234567890"),
            &stream_body,
        ),
        _ => {
            report(&mut control, "http", "POST", "/setup", &stream_body);
            report(&mut control, "rtsp", "SETUP", "*", &stream_body);
        }
    }

    let keys_body = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .to_bytes();
    // One coherent recipe per run: a receiver that dies on the RTSP spelling
    // never gets asked for it, so a surviving run means the recipe itself is
    // the one it takes rather than that the probe gave up early.
    if which == "http" {
        report(&mut control, "http", "POST", "/setup", &keys_body);
    } else if which == "rtsp" {
        report(&mut control, "rtsp", "SETUP", "*", &keys_body);
    }

    println!("--- RECORD ---");
    if which == "http" {
        report(&mut control, "http", "POST", "/record", &[]);
    } else if which == "rtsp" || which == "uri" {
        report(&mut control, "rtsp", "RECORD", "*", &[]);
    } else {
        report(&mut control, "http", "POST", "/record", &[]);
        report(&mut control, "rtsp", "RECORD", "*", &[]);
    }

    if std::env::args().nth(2).as_deref() == Some("ladder") {
        ladder(&mut control, &select);
    }
    if std::env::args().nth(2).as_deref() == Some("transport") {
        transport(&mut control, &host, &select);
    }
    if std::env::args().nth(2).as_deref() == Some("stream") {
        stream(&host, port, &select);
    }
    if std::env::args().nth(2).as_deref() == Some("session") {
        session_probe(&host, port, &select);
    }
    if std::env::args().nth(2).as_deref() == Some("stages") {
        stages(&host, port, &select);
    }
    if std::env::args().nth(2).as_deref() == Some("tcpmedia") {
        tcp_media(&host, port);
    }
}

/// One RTSP reply off a raw socket: what it says, and the body it promised.
fn read_reply(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    use std::io::Read;
    let mut head: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(0) => return ("<closed>".to_string(), Vec::new()),
            Ok(_) => head.push(byte[0]),
            Err(error) => return (format!("<read error {error}>"), Vec::new()),
        }
        if head.len() > 64 * 1024 {
            return ("<head too long>".to_string(), Vec::new());
        }
    }
    let text = String::from_utf8_lossy(&head[..head.len() - 4]).to_string();
    let length = text
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|line| line.split_once(':'))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 && stream.read_exact(&mut body).is_err() {
        return ("<body truncated>".to_string(), body);
    }
    let first = text.lines().next().unwrap_or("<none>").to_string();
    let headers: Vec<&str> = text
        .lines()
        .skip(1)
        .filter(|line| {
            let name = line.split(':').next().unwrap_or("").to_ascii_lowercase();
            !matches!(name.as_str(), "cseq" | "server" | "content-length")
        })
        .collect();
    (
        format!(
            "{first} | {} | body={} bytes",
            headers.join(" | "),
            body.len()
        ),
        body,
    )
}

/// The channel the AirPlay 1 receivers of the world leave untried: media as
/// interleaved frames on the RTSP connection itself.
///
/// PigeonCast faults inside `airplay_receiver.dll` on any RTP packet whose
/// payload reaches sixteen bytes, so the UDP path it names in its `Transport:`
/// answer cannot carry a picture from anybody. Asking it for the same session
/// over its own TCP connection is the one media channel left, and the answer to
/// that question is either a session that works or a receiver that cannot be
/// mirrored at all.
fn tcp_media(host: &str, port: u16) {
    use std::time::Duration;

    let mut probe = Probe::connect(host, port);
    println!("1 OPTIONS -> {}", probe.ask("OPTIONS", "*", &[], &[]).0);
    let octet = "application/octet-stream".to_string();
    let plist_type = "application/x-apple-binary-plist".to_string();
    let select = aerosend::airplay::fpsap::m1().expect("canonical FairPlay select");
    let m2 = probe.ask("POST", "/fp-setup", &[("Content-Type", octet.clone())], &select);
    println!("2 fp-setup M1 -> {}", m2.0);
    let m3 = aerosend::airplay::fpsap::m3(&m2.1).unwrap_or_default();
    println!(
        "2b fp-setup M3 ({} bytes) -> {}",
        m3.len(),
        probe
            .ask("POST", "/fp-setup", &[("Content-Type", octet)], &m3)
            .0
    );

    let transport = "RTP/AVP/TCP;unicast;interleaved=0-1;mode=record".to_string();
    let body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        )
        .to_bytes();
    println!(
        "3 SETUP with the plist body -> {}",
        probe.ask(
            "SETUP",
            "*",
            &[("Content-Type", plist_type.clone()), ("Transport", transport.clone())],
            &body
        )
        .0
    );
    println!(
        "3b SETUP with no body -> {}",
        probe.ask(
            "SETUP",
            "*",
            &[("Content-Type", plist_type.clone()), ("Transport", transport.clone())],
            &[]
        )
        .0
    );
    println!(
        "3c SETUP, legacy-style body -> {}",
        probe.ask(
            "SETUP",
            "*",
            &[
                ("Content-Type", plist_type.clone()),
                ("Transport", format!("{transport};"))
            ],
            &Plist::dict()
                .set("isScreenMirroringSession", true)
                .set("statusFlags", 0i64)
                .to_bytes()
        )
        .0
    );
    println!(
        "4 RECORD -> {}",
        probe
            .ask("RECORD", "*", &[("Content-Type", plist_type)], &[])
            .0
    );

    // The session, if it exists, is on this socket: a mirror record with no RTP
    // in front of it, inside the interleaved framing the standard describes.
    let mut header = [0u8; 128];
    let payload = aerosend::airplay::mirror::codec_config(
        &[0x67, 0x42, 0x00, 0x28, 0xab, 0x40, 0x28, 0x27],
        &[0x68, 0xce, 0x3c, 0x80],
    );
    header[0..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[4] = 1;
    header[6] = 0x01;
    header[8..16].copy_from_slice(&aerosend::airplay::mirror::ntp_now().to_le_bytes());
    header[16..20].copy_from_slice(&1920f32.to_le_bytes());
    header[20..24].copy_from_slice(&1080f32.to_le_bytes());
    let mut frame = Vec::new();
    frame.push(b'$');
    frame.push(0);
    frame.extend_from_slice(&((128 + payload.len()) as u16).to_be_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    println!("5 interleaved codec config, {} bytes", frame.len());
    if let Err(error) = probe.send(&frame) {
        println!("  write failed: {error}");
        return;
    }
    std::thread::sleep(Duration::from_millis(800));
    match probe.peek() {
        Ok(0) => println!("  the connection is closed: the receiver died"),
        Ok(got) => println!("  {got} bytes came back"),
        Err(error) => println!("  nothing came back: {error}"),
    }
    println!("6 is :{port} still answering? {}", probe.still_there());
}

/// The raw RTSP connection the media-channel probes need: the production
/// control channel cannot be borrowed for this, because these probes ask for a
/// transport that turns the same socket into a stream of frames.
struct Probe {
    stream: std::net::TcpStream,
    seq: u32,
    host: String,
    port: u16,
}

impl Probe {
    fn connect(host: &str, port: u16) -> Self {
        use std::io::Write;
        let mut stream = std::net::TcpStream::connect(format!("{host}:{port}"))
            .expect("tcp connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(4)))
            .ok();
        let _ = stream.flush();
        Self {
            stream,
            seq: 0,
            host: host.to_string(),
            port,
        }
    }

    fn ask(&mut self, method: &str, path: &str, extra: &[(&str, String)], body: &[u8]) -> (String, Vec<u8>) {
        use std::io::Write;
        self.seq += 1;
        let seq = self.seq;
        let mut message = format!("{method} {path} RTSP/1.0\r\nCSeq: {seq}\r\n");
        message.push_str("User-Agent: AirPlay/320.20\r\n");
        for (name, value) in extra {
            message.push_str(&format!("{name}: {value}\r\n"));
        }
        message.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let mut bytes = message.into_bytes();
        bytes.extend_from_slice(body);
        if self.stream.write_all(&bytes).is_err() {
            return ("<write failed>".to_string(), Vec::new());
        }
        read_reply(&mut self.stream)
    }

    fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        self.stream.write_all(bytes)
    }

    /// Whatever the receiver put back on the connection, as text where it is
    /// text.
    fn peek(&mut self) -> std::io::Result<usize> {
        use std::io::Read;
        let mut pending = [0u8; 4096];
        let got = self.stream.read(&mut pending)?;
        if got > 0 {
            println!(
                "  as text: {}",
                String::from_utf8_lossy(&pending[..got.min(200)])
                    .replace("\r\n", " / ")
            );
        }
        Ok(got)
    }

    fn still_there(&self) -> bool {
        std::net::TcpStream::connect(format!("{}:{}", self.host, self.port)).is_ok()
    }
}

/// Does this connection still answer?
///
/// A request that turns the control channel into a media stream is the one shape
/// a sender must not send twice: after it, the receiver reads frame bytes where
/// it used to read requests. Asking a harmless OPTIONS afterwards tells the two
/// apart — a normal reply means the request was only answered, silence or garbage
/// means the channel changed hands.
fn alive(control: &mut Control, label: &str) {
    let headers = [("User-Agent", "AirPlay/320.20".to_string())];
    if let Err(error) = control.read_deadline(std::time::Duration::from_millis(1500)) {
        println!("        {label} probe could not be timed: {error}");
        return;
    }
    match control.rtsp("OPTIONS", "*", &headers, &[]) {
        Ok(reply) => println!(
            "        {label}: OPTIONS still answered {} {} body={}",
            reply.status,
            reply.reason,
            reply.body.len()
        ),
        Err(error) => println!("        {label}: OPTIONS got no answer: {error}"),
    }
}

/// One request on a fresh connection, then the question of what the connection is
/// now for.
fn stream_once(host: &str, port: u16, select: &[u8], framing: &str, keys: &Plist) {
    let mut control = match aerosend::airplay::control::Control::connect(host, port) {
        Ok(control) => control,
        Err(error) => {
            println!("{framing} /stream: cannot connect: {error}");
            return;
        }
    };
    let octet = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let m2 = match control.rtsp("POST", "/fp-setup", &octet, select) {
        Ok(reply) => reply.body,
        Err(error) => {
            println!("{framing} /stream: FairPlay select failed: {error}");
            return;
        }
    };
    let m3 = fpsap::m3(&m2).unwrap_or_default();
    if let Err(error) = control.rtsp("POST", "/fp-setup", &octet, &m3) {
        println!("{framing} /stream: FairPlay key message failed: {error}");
        return;
    }
    let transport = "RTP/AVP/UDP;unicast;client_port=6000-6001;mode=record".to_string();
    let plist_headers = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("Transport", transport),
    ];
    let body = keys.to_bytes();
    match control.rtsp("SETUP", "*", &plist_headers, &body) {
        Ok(reply) => println!(
            "{framing:<5} SETUP -> {} {} transport [{:?}]",
            reply.status,
            reply.reason,
            reply.header("Transport").unwrap_or("<none>")
        ),
        Err(error) => println!("{framing:<5} SETUP -> {error}"),
    }
    let record_headers = [("User-Agent", "AirPlay/320.20".to_string())];
    match control.rtsp("RECORD", "*", &record_headers, &[]) {
        Ok(reply) => println!("{framing:<5} RECORD -> {} {}", reply.status, reply.reason),
        Err(error) => println!("{framing:<5} RECORD -> {error}"),
    }

    // The request that is supposed to turn this connection into the picture.
    let stream_headers = [("Content-Type", "application/x-apple-binary-plist".to_string()), ("User-Agent", "AirPlay/320.20".to_string())];
    let outcome = if framing == "http" {
        control.http("POST", "/stream", &stream_headers, &body)
    } else {
        control.rtsp("POST", "/stream", &stream_headers, &body)
    };
    match outcome {
        Ok(reply) => println!(
            "{framing:<5} POST /stream -> {} {} body={} client-info [{:?}]",
            reply.status,
            reply.reason,
            reply.body.len(),
            reply.header("Client-Info").unwrap_or("<none>")
        ),
        Err(error) => println!("{framing:<5} POST /stream -> {error}"),
    }
    alive(&mut control, "after POST /stream");
}

/// Is there a request that makes this receiver read frames on the control
/// channel?
///
/// The `Transport:` ports it names are UDP sockets it holds, so the picture does
/// not arrive on them over TCP, and its ANNOUNCE is refused in every SDP shape.
/// That leaves the request a receiver reads frames from on the connection that
/// asked for them, and the only two spellings of it are the RTSP and the HTTP
/// framing, with the keys under either the AirPlay names or the ones the early
/// mirror demos used.
fn stream(host: &str, port: u16, select: &[u8]) {
    let ekey: Vec<u8> = (0..72u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    let eiv: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(7)).collect();
    let apple = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .set("ekey", ekey.clone())
        .set("eiv", eiv.clone());
    let params = Plist::dict().set("param1", ekey).set("param2", eiv);
    for framing in ["rtsp", "http"] {
        println!("--- stream: {framing} framing, ekey/eiv ---");
        stream_once(host, port, select, framing, &apple);
        println!("--- stream: {framing} framing, param1/param2 ---");
        stream_once(host, port, select, framing, &params);
    }
}

/// One SETUP that carries a `Transport:` header, and everything the answer says.
fn transport_setup(
    control: &mut Control,
    label: &str,
    transport: &str,
    session: Option<&str>,
    body: &[u8],
) {
    let mut headers: Vec<(&str, String)> = vec![
        (
            "Content-Type",
            "application/x-apple-binary-plist".to_string(),
        ),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("Transport", transport.to_string()),
    ];
    if let Some(session) = session {
        headers.push(("Session", session.to_string()));
    }
    ask(control, label, "SETUP", "*", &headers, body);
}

/// Where does this receiver want the picture bytes?
///
/// A `Transport:` SETUP answers with the ports media is expected on, but a port
/// number does not say whether it is UDP or TCP or the same RTSP connection the
/// request came in on. This asks for all three spellings and then *probes* each
/// port the receiver named: a TCP connect answers the question for one port, and
/// a datagram plus a listen on our own socket answers it for the other.
fn transport(control: &mut Control, host: &str, select: &[u8]) {
    use std::net::{SocketAddr, TcpStream, UdpSocket};
    use std::time::Duration;

    println!("--- transport: FairPlay first, in rtsp framing ---");
    let octet = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let m2 = match control.rtsp("POST", "/fp-setup", &octet, select) {
        Ok(reply) => {
            println!("M1 -> {} {} body={}", reply.status, reply.reason, reply.body.len());
            reply.body
        }
        Err(error) => {
            println!("M1 -> {error}");
            return;
        }
    };
    let m3 = fpsap::m3(&m2).unwrap_or_default();
    match control.rtsp("POST", "/fp-setup", &octet, &m3) {
        Ok(reply) => println!(
            "M3 -> {} {} body={}",
            reply.status,
            reply.reason,
            reply.body.len()
        ),
        Err(error) => println!("M3 -> {error}"),
    }

    let ekey: Vec<u8> = (0..72u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    let eiv: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(7)).collect();
    let keys_body = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .set("ekey", ekey)
        .set("eiv", eiv)
        .to_bytes();

    // The ports we name have to exist, or a receiver that checks them before it
    // answers refuses the session and the refusal tells us nothing.
    let rtp = UdpSocket::bind("0.0.0.0:0").expect("bind rtp");
    let rtcp = UdpSocket::bind("0.0.0.0:0").expect("bind rtcp");
    let timing = UdpSocket::bind("0.0.0.0:0").expect("bind timing");
    let rtp_port = rtp.local_addr().unwrap().port();
    let rtcp_port = rtcp.local_addr().unwrap().port();
    let timing_port = timing.local_addr().unwrap().port();
    println!("local udp: rtp {rtp_port} rtcp {rtcp_port} timing {timing_port}");

    println!("--- transport: SETUP naming our own udp endpoints ---");
    let udp = format!(
        "RTP/AVP/UDP;unicast;client_port={rtp_port}-{rtcp_port};mode=record"
    );
    transport_setup(control, "SETUP * udp", &udp, None, &keys_body);
    // The same request twice: the first reply is the negotiation, and a receiver
    // that keeps session state answers the second with the same ports.
    let reply = control
        .rtsp(
            "SETUP",
            "*",
            &[
                ("Content-Type", "application/x-apple-binary-plist".to_string()),
                ("User-Agent", "AirPlay/320.20".to_string()),
                ("Transport", udp.clone()),
            ],
            &keys_body,
        )
        .expect("SETUP udp");
    let named = reply
        .header("Transport")
        .unwrap_or("<none>")
        .to_string();
    let session = reply.header("Session").map(str::to_string);
    println!("reply Transport [{named}] Session [{:?}]", session.as_deref());
    let server = named
        .split(';')
        .find(|part| part.starts_with("server_port="))
        .and_then(|part| part.split('=').nth(1))
        .and_then(|value| value.split('-').next())
        .and_then(|value| value.parse::<u16>().ok());
    let control_remote = aerosend::airplay::control::transport_port(&named, "control_port");
    let timing_remote = aerosend::airplay::control::transport_port(&named, "timing_port");
    println!("named: server {server:?} control {control_remote:?} timing {timing_remote:?}");

    println!("--- transport: is the named server port tcp, udp, or both? ---");
    for (label, candidate) in [
        ("server", server),
        ("control", control_remote),
        ("timing", timing_remote),
    ] {
        let Some(candidate) = candidate else { continue };
        let addr = format!("{host}:{candidate}");
        match addr.parse::<SocketAddr>() {
            Ok(socket) => match TcpStream::connect(&socket) {
                Ok(_) => println!("tcp {label} {addr}: accepted"),
                Err(error) => println!("tcp {label} {addr}: {error}"),
            },
            Err(error) => println!("tcp {label} {addr}: not parseable: {error}"),
        }
    }
    if let Some(server) = server {
        // An RTP-shaped packet: version 2, payload type 96, and a payload the
        // receiver can only place if it is reading the framing we guessed.
        let mut packet = vec![0x80u8, 96u8];
        packet.extend_from_slice(&1234u32.to_be_bytes());
        packet.extend_from_slice(&54321u32.to_be_bytes());
        packet.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        packet.extend_from_slice(&[0u8; 8]);
        let to = SocketAddr::new(
            host.parse().expect("host parses as an address"),
            server,
        );
        match rtp.send_to(&packet, to) {
            Ok(sent) => println!("udp send {sent} bytes to {to} via our rtp socket"),
            Err(error) => println!("udp send to {to}: {error}"),
        }
        for (label, socket) in [("rtp", &rtp), ("rtcp", &rtcp), ("timing", &timing)] {
            socket.set_read_timeout(Some(Duration::from_millis(500))).ok();
            let mut buffer = [0u8; 512];
            match socket.recv_from(&mut buffer) {
                Ok((len, from)) => println!("udp {label} <- {len} bytes from {from}: {:?}", &buffer[..len.min(24)]),
                Err(error) => println!("udp {label}: nothing back ({error})"),
            }
        }
    }

    println!("--- transport: the same SETUP over tcp endpoints ---");
    transport_setup(
        control,
        "SETUP * tcp+interleaved",
        "RTP/AVP/TCP;unicast;interleaved=0-1;mode=record",
        session.as_deref(),
        &keys_body,
    );
    transport_setup(
        control,
        "SETUP * udp +timing_port",
        &format!(
            "RTP/AVP/UDP;unicast;client_port={rtp_port}-{rtcp_port};mode=record;timing_port={timing_port}"
        ),
        session.as_deref(),
        &keys_body,
    );

    println!("--- transport: RECORD, then listen again ---");
    let mut headers: Vec<(&str, String)> = vec![("User-Agent", "AirPlay/320.20".to_string())];
    if let Some(session) = &session {
        headers.push(("Session", session.clone()));
    }
    ask(control, "RECORD *", "RECORD", "*", &headers, &[]);
    for (label, socket) in [("rtp", &rtp), ("rtcp", &rtcp), ("timing", &timing)] {
        socket.set_read_timeout(Some(Duration::from_millis(500))).ok();
        let mut buffer = [0u8; 512];
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => println!("after RECORD: udp {label} <- {len} bytes from {from}"),
            Err(_) => println!("after RECORD: udp {label} silent"),
        }
    }
    println!("--- transport: ANNOUNCE then SETUP, the order RAOP uses ---");
    let sdp = "v=0\r\no=- 1730000000000000 1730000000000000 IN IP4 127.0.0.1\r\n\
               s=iTunes\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 0 RTP/AVP 99\r\n\
               a=rtpmap:99 AppleVA/90000\r\na=control:*rtspmethod\r\n\
               a=x-source:166049\r\na=x-bufferduration:0\r\na=framerate:30\r\n\
               a=height:1080\r\na=width:1920\r\n";
    ask(
        control,
        "ANNOUNCE * mirror-sdp",
        "ANNOUNCE",
        "*",
        &[("Content-Type", "application/sdp".to_string())],
        sdp.as_bytes(),
    );
    transport_setup(
        control,
        "SETUP * after ANNOUNCE",
        &udp,
        None,
        &keys_body,
    );
}

/// One request, printed with its reply headers and body, because the answer this
/// probe wants is a port: whatever names one opened a stream, and the shape it is
/// named in says which media the receiver thinks the request was for.
fn ask(control: &mut Control, label: &str, method: &str, path: &str, headers: &[(&str, String)], body: &[u8]) {
    match control.rtsp(method, path, headers, body) {
        Ok(reply) => {
            println!("{label} -> {} {} body={}", reply.status, reply.reason, reply.body.len());
            for (name, value) in &reply.headers {
                if !matches!(name.as_str(), "Content-Length" | "Content-Type" | "CSeq") {
                    println!("        {name}: {value}");
                }
            }
            if let Ok(plist) = Plist::parse(&reply.body) {
                println!("        plist {plist:?}");
            }
        }
        Err(error) => println!("{label} -> {error}"),
    }
}

/// The session in the one framing this receiver answers, in the order an
/// AirPlay 1 sender uses: FairPlay first, then the SETUP that hands over the
/// key material, then whatever the receiver still wants, then RECORD.
fn ladder(control: &mut Control, select: &[u8]) {
    println!("--- ladder: FairPlay in rtsp framing ---");
    let headers = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let m2 = match control.rtsp("POST", "/fp-setup", &headers, select) {
        Ok(reply) => {
            println!("M1 -> {} {} body={}", reply.status, reply.reason, reply.body.len());
            reply.body
        }
        Err(error) => {
            println!("M1 -> {error}");
            return;
        }
    };
    let m3 = fpsap::m3(&m2).unwrap_or_else(|error| {
        println!("no M3 for that challenge: {error}");
        Vec::new()
    });
    println!("M3 built: {} bytes", m3.len());
    match control.rtsp("POST", "/fp-setup", &headers, &m3) {
        Ok(reply) => println!(
            "M3 -> {} {} body={} {:?}",
            reply.status,
            reply.reason,
            reply.body.len(),
            &reply.body[..reply.body.len().min(8)]
        ),
        Err(error) => println!("M3 -> {error}"),
    }

    println!("--- ladder: SETUP with key material ---");
    let ekey: Vec<u8> = (0..72u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    let eiv: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(7)).collect();
    let keys_body = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .set("ekey", ekey)
        .set("eiv", eiv)
        .to_bytes();
    report(control, "rtsp", "SETUP", "*", &keys_body);

    println!("--- ladder: SETUP naming the video stream ---");
    let stream_body = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)
                .set("dataPort", 5000i64)]),
        )
        .to_bytes();
    report(control, "rtsp", "SETUP", "*", &stream_body);

    println!("--- ladder: RECORD ---");
    report(control, "rtsp", "RECORD", "*", &[]);

    println!("--- ladder: SETUP variants ---");
    let plist_headers = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let with_transport = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        (
            "Transport",
            "RTP/AVP/UDP;unicast;client_port=6000-6001;mode=record".to_string(),
        ),
    ];
    ask(control, "SETUP * +Transport", "SETUP", "*", &with_transport, &keys_body);
    let uri = "rtsp://127.0.0.1:7000/".to_string();
    ask(control, "SETUP <uri>", "SETUP", &uri, &plist_headers, &keys_body);
    ask(control, "RECORD +streams body", "RECORD", "*", &plist_headers, &stream_body);
}

/// Whether a `streams` SETUP works once a session exists, and whether an
/// ANNOUNCE of any of the shapes a RAOP-lineage receiver parses gets through.
///
/// The receiver refuses the stream SETUP with 400 while answering the legacy
/// `Transport:` SETUP with a real session id, which leaves two readings of the
/// same reply: either it has no handler for `streams` at all, or it rejects the
/// request for the same reason an RTSP server rejects anything that arrives
/// before the session it belongs to. Only the first means the picture is out of
/// reach over this dialect, so each attempt opens its own session with the
/// transport this receiver does answer and then puts the request behind it.
///
/// A reply that carries `dataPort` says the second reading is right and the
/// mirror connection this sender already dials is reachable after all.
fn session_probe(host: &str, port: u16, select: &[u8]) {
    let ekey: Vec<u8> = (0..72u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    let eiv: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(7)).collect();
    let keys = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .set("ekey", ekey)
        .set("eiv", eiv);
    let streams = Plist::dict().set(
        "streams",
        Plist::Array(vec![Plist::dict()
            .set("type", 110i64)
            .set("streamConnectionID", 1234567890i64)]),
    );
    let audio_streams = Plist::dict().set(
        "streams",
        Plist::Array(vec![Plist::dict()
            .set("type", 96i64)
            .set("ct", 4i64)
            .set("spf", 1024i64)
            .set("controlPort", 6000i64)
            .set("usingScreen", true)]),
    );

    println!("--- streams behind a session ---");
    for (label, body, again) in [
        (
            "SETUP stream 110 + Session",
            streams.to_bytes(),
            "RTP/AVP/UDP;unicast;client_port=6000-6001;mode=record",
        ),
        (
            "SETUP stream 110 + Session only",
            streams.to_bytes(),
            "",
        ),
        (
            "SETUP stream 96 + Session",
            audio_streams.to_bytes(),
            "",
        ),
        ("SETUP keys again + Session", keys.to_bytes(), ""),
    ] {
        let first = if again.is_empty() { None } else { Some(again) };
        match open_session(host, port, select, first) {
            Some((mut control, session)) => ask(
                &mut control,
                label,
                "SETUP",
                "*",
                &headers_for(again, session.as_deref()),
                &body,
            ),
            None => println!("{label} -> no session could be opened"),
        }
    }

    println!("--- ANNOUNCE shapes ---");
    for (label, sdp) in sdp_shapes() {
        for behind_session in [false, true] {
            let head = [
                ("Content-Type", "application/sdp".to_string()),
                ("User-Agent", "AirPlay/320.20".to_string()),
            ];
            if behind_session {
                if let Some((mut control, session)) =
                    open_session(host, port, select, Some("RTP/AVP/UDP;unicast;client_port=6000-6001;mode=record"))
                {
                    let mut headers: Vec<(&str, String)> = head.to_vec();
                    if let Some(value) = &session {
                        headers.push(("Session", value.clone()));
                    }
                    ask(
                        &mut control,
                        &format!("{label} + Session"),
                        "ANNOUNCE",
                        "*",
                        &headers,
                        sdp.as_bytes(),
                    );
                }
            } else {
                match Control::connect(host, port) {
                    Ok(mut control) => {
                        ask(&mut control, &label, "ANNOUNCE", "*", &head, sdp.as_bytes())
                    }
                    Err(error) => println!("{label} -> connect: {error}"),
                }
            }
        }
    }
}

/// The `Transport:` SETUP this receiver answers, with the session id it hands
/// back. The client ports the transport names are the caller's, so a sender that
/// wants retransmit requests answered can bind them for real.
fn open_session(
    host: &str,
    port: u16,
    select: &[u8],
    transport: Option<&str>,
) -> Option<(Control, Option<String>)> {
    let mut control = Control::connect(host, port).ok()?;
    let octet = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let m2 = control.rtsp("POST", "/fp-setup", &octet, select).ok()?.body;
    let m3 = fpsap::m3(&m2).unwrap_or_default();
    let _ = control.rtsp("POST", "/fp-setup", &octet, &m3);
    let body = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .to_bytes();
    let headers = [
        (
            "Content-Type",
            "application/x-apple-binary-plist".to_string(),
        ),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("Transport", transport?.to_string()),
    ];
    let reply = control.rtsp("SETUP", "*", &headers, &body).ok()?;
    let session = reply
        .header("Session")
        .map(|value| value.split(';').next().unwrap_or(value).trim().to_string());
    println!(
        "        session SETUP -> {} {} Session [{:?}] Transport [{:?}]",
        reply.status,
        reply.reason,
        reply.header("Session").unwrap_or("<none>"),
        reply.header("Transport").unwrap_or("<none>")
    );
    Some((control, session))
}

fn headers_for(
    transport: &str,
    session: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut headers: Vec<(&str, String)> = vec![
        (
            "Content-Type",
            "application/x-apple-binary-plist".to_string(),
        ),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    if !transport.is_empty() {
        headers.push(("Transport", transport.to_string()));
    }
    if let Some(value) = session {
        headers.push(("Session", value.to_string()));
    }
    headers
}

/// The SDP bodies a receiver in the RAOP line parses for an ANNOUNCE: the audio
/// one iTunes used to send, and the video ones an AirPlay 1 mirror sender sends.
fn sdp_shapes() -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    out.push((
        "ANNOUNCE audio (AppleLossless)",
        "v=0\r\no=iTunes 3149398073 0 IN IP4 127.0.0.1\r\ns=iTunes\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 AppleLossless\r\na=fmtp:96 350 0 16 40 10 65000 200 0\r\n".to_string(),
    ));
    out.push((
        "ANNOUNCE audio (AAC)",
        "v=0\r\no=iTunes 1 0 IN IP4 127.0.0.1\r\ns=iTunes\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 mpeg4-generic/44100/2\r\na=fmtp:96 profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=1490\r\n".to_string(),
    ));
    out.push((
        "ANNOUNCE video (AppleVDU/110)",
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=AirPlay\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=video 0 RTP/AVP 110\r\na=rtpmap:110 AppleVDU/90000\r\na=fmtp:110 scale=2;rect=0,0,0,0;alt_scaling=full\r\n".to_string(),
    ));
    out.push((
        "ANNOUNCE video (no fmtp)",
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=AirPlay\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=video 0 RTP/AVP 110\r\na=rtpmap:110 AppleVDU/90000\r\n".to_string(),
    ));
    out.push((
        "ANNOUNCE video (H264/99)",
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=AirPlay\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=video 0 RTP/AVP 99\r\na=rtpmap:99 H264/90000\r\na=control:trackID=1\r\n".to_string(),
    ));
    out
}

/// One request at a time, with "is it still alive?" asked after each.
///
/// PigeonCast's crashpad writes a minidump the moment its `airplay_receiver.dll`
/// faults, so a listing of its report directory is a sharper liveness oracle than
/// the control channel: a step that leaves a new dump behind did not merely stall
/// the receiver, it killed it, and the last step that was answered says which one.
/// `AEROSEND_CRASH_DIR` points at that directory.
fn stages(host: &str, port: u16, select: &[u8]) {
    use std::net::UdpSocket;
    use std::path::PathBuf;
    use std::time::Duration;

    // What the receiver says about pairing, on its own, with no media behind it.
    if std::env::var("AEROSEND_STAGE_SHAPE").unwrap_or_default() == "pv" {
        pair_verify_probe(host, port);
        return;
    }

    let crash_dir = std::env::var("AEROSEND_CRASH_DIR").ok().map(PathBuf::from);
    let mut seen: Vec<String> = Vec::new();
    if let Some(dir) = crash_dir.as_ref() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            seen = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            seen.sort();
        }
        println!("crash dir {}: {} entries already there", dir.display(), seen.len());
    }

    let ua = [("User-Agent", "AirPlay/320.20".to_string())];
    let octet = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let mut control = Control::connect(host, port).expect("stages: connect");
    let mut named: Option<u16> = None;
    let mut session: Option<String> = None;
    let mut control_transport = String::new();

    for (label, outcome) in [
        (
            "1 OPTIONS *",
            control
                .rtsp("OPTIONS", "*", &ua, &[])
                .map(|r| format!("{} {} body={}", r.status, r.reason, r.body.len())),
        ),
        (
            "2 GET /info",
            control
                .rtsp("GET", "/info", &ua, &[])
                .map(|r| format!("{} {} body={}", r.status, r.reason, r.body.len())),
        ),
    ] {
        println!("{label} -> {}", outcome.unwrap_or_else(|e| e.to_string()));
        watch(host, port, label, &crash_dir, &mut seen);
    }

    // AirPlay 2 asks a receiver to verify the sender before it names a media
    // channel, and a receiver that answers this one runs the newer protocol,
    // where a picture travels on a data stream instead of a `Transport:` port.
    let verify = aerosend::airplay::pairing::PairVerify::start();
    let challenge = verify.challenge();
    println!(
        "3 POST /pair-verify m1 ({} bytes) -> {}",
        challenge.len(),
        control
            .rtsp("POST", "/pair-verify", &octet, &challenge)
            .map(|r| format!(
                "{} {} body={} {}",
                r.status,
                r.reason,
                r.body.len(),
                r.body
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .chunks(12)
                    .map(|row| row.join(""))
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
            .unwrap_or_else(|e| e.to_string())
    );
    watch(host, port, "after pair-verify", &crash_dir, &mut seen);

    println!(
        "4 POST /fp-setup m1 ({} bytes) -> {}",
        select.len(),
        control
            .rtsp("POST", "/fp-setup", &octet, select)
            .map(|r| format!("{} {} body={}", r.status, r.reason, r.body.len()))
            .unwrap_or_else(|e| e.to_string())
    );
    watch(host, port, "after fp-setup m1", &crash_dir, &mut seen);

    // The key message needs the select reply, so the two cannot be table-driven.
    let m2 = control
        .rtsp("POST", "/fp-setup", &octet, select)
        .map(|r| r.body)
        .unwrap_or_default();
    let m3 = fpsap::m3(&m2).unwrap_or_default();
    println!(
        "4 POST /fp-setup m3 ({} bytes) -> {}",
        m3.len(),
        control
            .rtsp("POST", "/fp-setup", &octet, &m3)
            .map(|r| format!("{} {} body={}", r.status, r.reason, r.body.len()))
            .unwrap_or_else(|e| e.to_string())
    );
    watch(host, port, "after fp-setup m3", &crash_dir, &mut seen);

    let rtp = UdpSocket::bind("0.0.0.0:0").expect("bind rtp");
    let rtcp = UdpSocket::bind("0.0.0.0:0").expect("bind rtcp");
    let rtp_port = rtp.local_addr().unwrap().port();
    let rtcp_port = rtcp.local_addr().unwrap().port();
    let transport = format!("RTP/AVP/UDP;unicast;client_port={rtp_port}-{rtcp_port};mode=record");
    let mut body = Plist::dict();
    // Production's first SETUP carries this pair, and the probe's did not: a
    // receiver may only allocate a decoder for a session it is told is a
    // mirrored screen, which would leave every surviving probe run decoding
    // nothing at all. `AEROSEND_STAGE_MIRRORFLAG=1` puts the flag in.
    if std::env::var("AEROSEND_STAGE_MIRRORFLAG").is_ok() {
        body = body.set("isScreenMirroringSession", true).set("statusFlags", 0i64);
    }
    let body = body
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567890i64)]),
        )
        .to_bytes();
    let headers = [
        ("Content-Type", "application/x-apple-binary-plist".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
        ("Transport", transport.clone()),
    ];
    match control.rtsp("SETUP", "*", &headers, &body) {
        Ok(reply) => {
            let transport = reply.header("Transport").unwrap_or("<none>").to_string();
            control_transport = transport.clone();
            session = reply.header("Session").map(str::to_string);
            named = aerosend::airplay::control::transport_port(&transport, "server_port");
            println!(
                "5 SETUP * transport -> {} {} transport [{transport}] session [{:?}]",
                reply.status,
                reply.reason,
                session.as_deref()
            );
        }
        Err(error) => println!("5 SETUP * transport -> {error}"),
    }
    watch(host, port, "after Transport SETUP", &crash_dir, &mut seen);

    let mut record_headers: Vec<(&str, String)> = vec![("User-Agent", "AirPlay/320.20".to_string())];
    if let Some(session) = &session {
        record_headers.push(("Session", session.clone()));
    }
    println!(
        "6 RECORD * -> {}",
        control
            .rtsp("RECORD", "*", &record_headers, &[])
            .map(|r| format!("{} {}", r.status, r.reason))
            .unwrap_or_else(|e| e.to_string())
    );
    watch(host, port, "after RECORD", &crash_dir, &mut seen);

    let Some(server) = named else {
        println!("no server port was named; the media steps cannot be staged");
        return;
    };
    // The reply names three ports. `server_port` is where the standard dialect
    // says media goes, but a receiver that put its media elsewhere would fault
    // exactly the way this one did on the port it never reads, so each of the
    // three gets asked with the same packet.
    let which = std::env::var("AEROSEND_STAGE_PORT").unwrap_or_else(|_| "server".to_string());
    let port_number = match which.as_str() {
        "control" => aerosend::airplay::control::transport_port(
            &control_transport, "control_port",
        )
        .unwrap_or(server),
        "timing" => aerosend::airplay::control::transport_port(
            &control_transport, "timing_port",
        )
        .unwrap_or(server),
        _ => server,
    };
    let peer: std::net::SocketAddr = format!("{host}:{port_number}")
        .parse()
        .expect("peer address");
    println!("media peer is {peer} via {which}_port");

    // The one variable the surviving run and the faulting run have not been
    // separated on yet: how a frame is cut into datagrams. Here every picture
    // leaves as a single datagram whose 128-byte header states exactly the
    // payload that datagram carries, with no RTP in front of it and nothing
    // split across two sends. A receiver that memcpy()s `size` bytes out of the
    // datagram it just read can only survive this shape.
    if std::env::var("AEROSEND_STAGE_SHAPE")
        .unwrap_or_default()
        .starts_with("rawframe")
    {
        raw_frames(host, port, &rtp, peer, &crash_dir, &mut seen);
        return;
    }

    // A picture stream on its own, with none of the traffic the full pipeline
    // puts on the network around it — no keepalive, no PTP, no OPTIONS poll.
    // The question this answers is whether the media is what faults the
    // receiver, or the noise beside it is.
    if std::env::var("AEROSEND_STAGE_SHAPE")
        .unwrap_or_default()
        .starts_with("frames")
    {
        use aerosend::airplay::h264::Nal;
        let media = std::sync::Arc::new(aerosend::airplay::ptp::MediaClock::new());
        let mut writer = aerosend::airplay::mirror::MirrorWriter::connect_udp(
            rtp.try_clone().expect("clone rtp"),
            peer,
            &[0u8; 16],
            &[0u8; 32],
            "1234567890",
            false,
            &[0u8; 16],
            media,
            aerosend::airplay::mirror::MediaDialect::standard(),
        )
        .expect("frames: udp writer");
        // The encoder's own output, when a capture is named: the surviving
        // synthetic run and the faulting full session differ in what the
        // pictures are made of, and only a real stream separates the content
        // from the traffic beside it.
        let capture = std::env::var("AEROSEND_STAGE_H264").ok().map(PathBuf::from);
        let mut sps = vec![0x67u8, 0x42, 0x00, 0x28, 0xab, 0x40, 0x28, 0x27];
        let mut pps = vec![0x68u8, 0xce, 0x3c, 0x80];
        let mut pictures: Vec<Vec<Nal>> = Vec::new();
        if let Some(path) = &capture {
            let bytes = std::fs::read(path).expect("read the h264 capture");
            let mut reader = aerosend::airplay::h264::AccessUnitReader::new();
            pictures = reader.push(&bytes);
            pictures.extend(reader.finish());
            println!("capture {}: {} pictures", path.display(), pictures.len());
            for unit in &pictures {
                for nal in unit {
                    match nal.nal_type() {
                        aerosend::airplay::h264::NalType::Sps => sps = nal.data.clone(),
                        aerosend::airplay::h264::NalType::Pps => pps = nal.data.clone(),
                        _ => {}
                    }
                }
            }
            println!("capture sps={} pps={} bytes", sps.len(), pps.len());
        }
        println!(
            "f1 codec config -> {:?}",
            writer.write_codec_config(
                &sps,
                &pps,
                (1920, 1080),
                (1920, 1080),
                aerosend::airplay::mirror::ntp_now()
            )
        );
        watch(host, port, "after the codec config", &crash_dir, &mut seen);
        if pictures.is_empty() {
            println!(
                "f2 idr -> {:?}",
                writer.write_video(
                    &[Nal {
                        data: vec![0x65, 0x88, 0x80, 0x05, 0x1e, 0x49, 0xa0, 0x10, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e],
                    }],
                    aerosend::airplay::mirror::ntp_now()
                )
            );
            let _ = writer.pump();
            watch(host, port, "after the idr", &crash_dir, &mut seen);
            // Twenty pictures, none of them asked about in between: if the media
            // is what faults the receiver, it faults here with nothing else on
            // the wire.
            for i in 0..20 {
                let ntp = aerosend::airplay::mirror::ntp_now();
                let _ = writer.write_video(
                    &[Nal {
                        data: [vec![0x41u8, 0x9a, 0x00, 0x04], vec![0x21u8; 20_000]].concat(),
                    }],
                    ntp,
                );
                let _ = writer.pump();
                std::thread::sleep(Duration::from_millis(200));
                // The once-a-second keepalive the real pipeline puts on the same
                // socket: a bare record with no payload. It is the one media write
                // the surviving shape test never repeated.
                if i % 5 == 4 {
                    let _ = writer.write_heartbeat();
                    println!("f{} sent, {} queued, heartbeat written", i + 3, writer.queued());
                }
            }
        } else {
            for (index, unit) in pictures.iter().take(120).enumerate() {
                let ntp = aerosend::airplay::mirror::ntp_now();
                let _ = writer.write_video(unit, ntp);
                let _ = writer.pump();
                std::thread::sleep(Duration::from_millis(100));
                if index % 10 == 9 {
                    let _ = writer.write_heartbeat();
                    println!("p{} sent, {} queued", index + 1, writer.queued());
                }
            }
        }
        watch(host, port, "after the pictures", &crash_dir, &mut seen);
        return;
    }

    // One datagram of one shape, then the question of whether the receiver is
    // still there. `AEROSEND_STAGE_SHAPE` picks the shape and each shape is its
    // own run, because a receiver that has faulted cannot answer for the next.
    let shape = std::env::var("AEROSEND_STAGE_SHAPE").unwrap_or_else(|_| "stream".to_string());
    let rtp_head = [0x80u8, 96, 0, 1, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0x78];
    // The same packet with the extension bit set and a one-word extension, which
    // is the shape a receiver needs if it reads past the fixed header at all.
    let mut extended = vec![0x90u8, 96, 0, 1, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0x78];
    extended.extend_from_slice(&[0xBEu8, 0xDE, 0, 1, 0, 0, 0, 0]);
    let mut packet: Vec<u8> = Vec::new();
    let sized = |prefix: &[u8], count: usize| -> Vec<u8> {
        let mut body = prefix.to_vec();
        body.resize(prefix.len() + count, 0);
        body
    };
    match shape.as_str() {
        // Anything at all on the port: no framing the receiver could recognise.
        "junk" => packet.extend_from_slice(&[0u8; 4]),
        // An empty RTP packet: the transport, with no media in it.
        "rtp" => packet.extend_from_slice(&rtp_head),
        // A mirror record on its own, which is what the same media looks like
        // over the TCP port the standard dialect names.
        "record" => packet.extend_from_slice(&record_header(0, 2, 0x1e)),
        // An RTP packet carrying a payload, with the payload's length varied:
        // the first length that faults the receiver is the size it assumed.
        "payload" => packet.extend_from_slice(&sized(&rtp_head, 64)),
        // The same bytes with no RTP header in front of them, which tells the
        // parser fault apart from a plain size fault.
        s if s.starts_with("z") => {
            let count: usize = s[1..].parse().unwrap_or(16);
            packet = sized(&[], count);
        }
        // A mirror record and its payload, with no RTP framing: the media the
        // standard dialect writes, over the port this receiver named.
        s if s.starts_with("r") => {
            let count: usize = s[1..].parse().unwrap_or(32);
            packet = sized(&record_header(count as u32, 0x1000, 0), count);
        }
        // RTP framing over a picture-shaped payload, with no record header.
        s if s.starts_with("p") => {
            let count: usize = s[1..].parse().unwrap_or(64);
            packet = sized(&rtp_head, count);
        }
        // The same, with the header extension present.
        s if s.starts_with("e") => {
            let count: usize = s[1..].parse().unwrap_or(64);
            packet = sized(&extended, count);
        }
        // What AeroSend sends today: RTP, then the 128-byte record, then bytes.
        _ => {
            packet.extend_from_slice(&rtp_head);
            packet.extend_from_slice(&record_header(8, 1, 0x0116));
            packet.extend_from_slice(&[0u8; 8]);
        }
    }
    let raw = UdpSocket::bind("0.0.0.0:0").expect("bind raw");
    println!(
        "7 {shape}: {} bytes -> {:?}",
        packet.len(),
        raw.send_to(&packet, peer)
    );
    std::thread::sleep(Duration::from_millis(400));
    watch(host, port, "after the first datagram", &crash_dir, &mut seen);
}

/// Read what the receiver says about pairing, and see whether our own
/// pair-verify can finish against it.
///
/// A receiver that answers `/info` and `/pair-verify` at all is running the
/// newer protocol; the question is whether its step two is the one we can sign.
fn pair_verify_probe(host: &str, port: u16) {
    use aerosend::airplay::pairing::PairVerify;
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .chunks(16)
            .map(|row| row.join(""))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let ua = [("User-Agent", "AirPlay/320.20".to_string())];
    let octet = [
        ("Content-Type", "application/octet-stream".to_string()),
        ("User-Agent", "AirPlay/320.20".to_string()),
    ];
    let mut control = Control::connect(host, port).expect("pv: connect");
    let info = control
        .rtsp("GET", "/info", &ua, &[])
        .expect("pv: GET /info");
    println!("GET /info -> {} body={}", info.status, info.body.len());
    let plist = aerosend::airplay::plist::Plist::parse(&info.body).expect("pv: /info is a plist");
    for key in ["model", "name", "sourceVersion", "statusFlags", "vv"] {
        println!("  {key} = {:?}", plist.get(key));
    }
    let pk = plist
        .get("pk")
        .and_then(|value| value.as_data())
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default();
    println!("pk {} bytes: {}", pk.len(), hex(&pk));
    if let Some(displays) = plist.get("displays") {
        println!("displays: {displays:?}");
    }

    let verify = PairVerify::start();
    let m1 = verify.challenge();
    println!("m1 {} bytes: {}", m1.len(), hex(&m1));
    let m2 = control
        .rtsp("POST", "/pair-verify", &octet, &m1)
        .expect("pv: POST /pair-verify");
    println!("m2 -> {} {} body={}: {}", m2.status, m2.reason, m2.body.len(), hex(&m2.body));

    let mut identity = [0u8; 32];
    identity[..pk.len().min(32)].copy_from_slice(&pk[..pk.len().min(32)]);
    let mut verify = verify;
    match verify.finish(&m2.body, &identity) {
        Ok(m3) => println!("m3 {} bytes: {}", m3.len(), hex(&m3)),
        Err(error) => println!("finish failed: {error}"),
    }
    // The AP2 session and stream negotiation, asked for in the open: a receiver
    // that has them answers with a plist even before pairing is settled.
    for (method, path, body) in [
        ("POST", "/session", "<plist version=\"1.0\"><dict><key>list-identifier</key><string>5A:97:C0:A9:0B:F7</string><key>active-category</key><string>3</string></dict></plist>"),
        ("PUT", "/stream.plist", "<plist version=\"1.0\"><dict><key>device</key><dict><key>model</key><string>iPhone14,3</string><key>name</key><string>AeroSend</string></dict></dict></plist>"),
    ] {
        let reply = control.rtsp(method, path, &[("Content-Type", "application/x-apple-binary-plist".to_string()), ("User-Agent", "AirPlay/320.20".to_string())], body.as_bytes());
        match reply {
            Ok(reply) => println!("{method} {path} -> {} {} body={}", reply.status, reply.reason, reply.body.len()),
            Err(error) => println!("{method} {path} -> {error}"),
        }
    }
}

/// Every picture as one datagram: the record header says what that datagram
/// holds, and nothing is split, wrapped, or repeated.
///
/// The shape is the one a receiver can parse by trusting the length field in
/// front of it — a `memcpy(buf, data + 128, size)` out of a buffer that is
/// exactly `128 + size` bytes. Anything else (RTP in front, or one header whose
/// length covers bytes the datagram does not carry) asks that copy to read past
/// the end, which is the fault the PigeonCast receiver takes.
fn raw_frames(
    host: &str,
    port: u16,
    rtp: &std::net::UdpSocket,
    peer: std::net::SocketAddr,
    crash_dir: &Option<std::path::PathBuf>,
    seen: &mut Vec<String>,
) {
    use aerosend::airplay::h264::Nal;
    use std::net::UdpSocket;
    use std::path::PathBuf;
    use std::time::Duration;
    let path = PathBuf::from(
        std::env::var("AEROSEND_STAGE_H264").expect("rawframe: name a capture with AEROSEND_STAGE_H264"),
    );
    let bytes = std::fs::read(&path).expect("read the h264 capture");
    let mut reader = aerosend::airplay::h264::AccessUnitReader::new();
    let mut pictures: Vec<Vec<Nal>> = reader.push(&bytes);
    pictures.extend(reader.finish());
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    for unit in &pictures {
        for nal in unit {
            match nal.nal_type() {
                aerosend::airplay::h264::NalType::Sps => sps = nal.data.clone(),
                aerosend::airplay::h264::NalType::Pps => pps = nal.data.clone(),
                _ => {}
            }
        }
    }
    println!("capture {}: {} pictures, sps={} pps={}", path.display(), pictures.len(), sps.len(), pps.len());

    let mut datagram = Vec::new();
    let mut largest = 0usize;
    // The same complete records, one per datagram, with an RTP header in front
    // of them: the receiver's own `Transport:` answer named a UDP port, so a
    // sender that never puts RTP on it is guessing. `AEROSEND_STAGE_RTP` picks.
    let wrap = std::env::var("AEROSEND_STAGE_RTP").is_ok();
    let mut seq: u16 = 0;
    let mut emit = move |body: &[u8], marker: bool, socket: &std::net::UdpSocket| -> std::io::Result<usize> {
        if !wrap {
            return socket.send_to(body, peer);
        }
        let mut packet = Vec::with_capacity(body.len() + 12);
        packet.extend_from_slice(&[0x80u8, if marker { 0x80 | 96 } else { 96 }]);
        packet.extend_from_slice(&seq.to_be_bytes());
        seq = seq.wrapping_add(1);
        packet.extend_from_slice(&[0u8; 4]);
        packet.extend_from_slice(&[0x12u8, 0x34, 0x56, 0x78]);
        packet.extend_from_slice(body);
        socket.send_to(&packet, peer)
    };
    // The decoder config, in the clear, as its own single record.
    let config = aerosend::airplay::mirror::codec_config(&sps, &pps);
    datagram.clear();
    datagram.extend_from_slice(&record_header(config.len() as u32, 1, 0x0116));
    datagram.extend_from_slice(&config);
    largest = largest.max(datagram.len());
    println!("r1 codec config -> {:?} ({} bytes)", emit(&datagram, true, rtp), datagram.len());
    watch(host, port, "after the codec config", crash_dir, seen);

    for (index, unit) in pictures.iter().take(120).enumerate() {
        let vcl: Vec<Nal> = unit
            .iter()
            .filter(|nal| matches!(nal.data.first().map(|byte| byte & 0x1f), Some(1..=5)))
            .cloned()
            .collect();
        if vcl.is_empty() {
            continue;
        }
        let keyframe = vcl.iter().any(|nal| nal.is_idr());
        let payload = aerosend::airplay::mirror::avcc(&vcl);
        datagram.clear();
        datagram.extend_from_slice(&record_header(
            payload.len() as u32,
            if keyframe { 0x1000 } else { 0 },
            0,
        ));
        datagram.extend_from_slice(&payload);
        largest = largest.max(datagram.len());
        if datagram.len() > 65_495 {
            // Production splits a picture this large into several records that
            // each state their own length, because a keystream byte that never
            // goes out would desync the rest of the session. Whether THIS shape
            // is what faults the receiver is the one question the surviving
            // whole-record runs could not answer, so `AEROSEND_STAGE_SPLIT=1`
            // replays it on the same rig.
            if std::env::var("AEROSEND_STAGE_SPLIT").is_ok() {
                let limit = 65_495 - 128;
                let mut offset = 0;
                let mut parts = 0;
                while offset < payload.len() {
                    let take = (payload.len() - offset).min(limit);
                    let mut record = record_header(take as u32, if keyframe { 0x1000 } else { 0 }, 0).to_vec();
                    record.extend_from_slice(&payload[offset..offset + take]);
                    let _ = emit(&record, true, rtp);
                    offset += take;
                    parts += 1;
                }
                println!(
                    "p{} split into {parts} records ({} bytes)",
                    index + 1,
                    datagram.len()
                );
                continue;
            }
            println!("p{} skipped: {} bytes will not fit one datagram", index + 1, datagram.len());
            continue;
        }
        let sent = emit(&datagram, true, rtp);
        if index % 10 == 9 {
            println!("p{} sent {:?} ({} bytes)", index + 1, sent, datagram.len());
            let bare = record_header(0, 2, 0x1e);
            let _ = emit(&bare, true, rtp);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("largest datagram {largest} bytes");
    watch(host, port, "after the pictures", crash_dir, seen);
}

/// A 128-byte AirPlay 1 mirror record header, little-endian, with no payload.
fn record_header(size: u32, kind: u16, option: u16) -> [u8; 128] {
    let mut header = [0u8; 128];
    header[0..4].copy_from_slice(&size.to_le_bytes());
    header[4..6].copy_from_slice(&kind.to_le_bytes());
    header[6..8].copy_from_slice(&option.to_le_bytes());
    header[8..16].copy_from_slice(&aerosend::airplay::mirror::ntp_now().to_le_bytes());
    header[16..20].copy_from_slice(&1920f32.to_le_bytes());
    header[20..24].copy_from_slice(&1080f32.to_le_bytes());
    header
}

/// Did the receiver survive the step that just ran?
fn watch(host: &str, port: u16, label: &str, dir: &Option<std::path::PathBuf>, seen: &mut Vec<String>) {
    use std::time::Duration;
    std::thread::sleep(Duration::from_millis(700));
    let live = match Control::connect(host, port) {
        Ok(mut probe) => {
            let headers = [("User-Agent", "AirPlay/320.20".to_string())];
            match probe.rtsp("OPTIONS", "*", &headers, &[]) {
                Ok(reply) => format!("alive (OPTIONS {} {})", reply.status, reply.reason),
                Err(error) => format!("port accepts, no answer: {error}"),
            }
        }
        Err(error) => format!("DEAD ({error})"),
    };
    let fresh = match dir.as_ref().and_then(|dir| std::fs::read_dir(dir).ok()) {
        Some(entries) => {
            let mut now: Vec<String> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            now.sort();
            let added: Vec<String> = now.iter().filter(|name| !seen.contains(name)).cloned().collect();
            *seen = now;
            added
        }
        None => Vec::new(),
    };
    println!("        {label}: {live}{}", if fresh.is_empty() { String::new() } else { format!(" NEW CRASH DUMP {fresh:?}") });
}
