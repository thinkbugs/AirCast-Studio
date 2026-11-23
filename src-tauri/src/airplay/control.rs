//! The control connection: one socket that speaks both RTSP and HTTP/1.1.
//!
//! AirPlay puts two dialects on the same port. RAOP is RTSP - OPTIONS, ANNOUNCE,
//! SETUP, RECORD with an SDP body. A mirroring session is plain HTTP/1.1 -
//! GET /info, POST /pair-verify, POST /setup with a binary plist. The receiver
//! accepts either framing, so one client carries both and the only difference is
//! the version token on the request line.
//!
//! Bodies are bytes, never strings: an fp-setup message is 164 opaque bytes and a
//! SETUP reply is a binary plist. Content-Length is always sent, and a reply is
//! read as headers plus exactly that many bytes, which keeps the socket on a
//! message boundary for the next request. A peer that closes mid-session reads as
//! None rather than a truncated body.

use anyhow::{bail, Context, Result};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::airplay::hap_session::HapSession;
use crate::airplay::AIRPLAY_USER_AGENT;
use crate::airplay::plist::Plist;

/// A LAN peer answers in milliseconds or is not answering; a long timeout only
/// makes a dead receiver look like a slow one.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the sender waits on the request that opens a session.
///
/// A mirroring SETUP is the one thing a receiver sits on while it decides: an
/// iMac whose AirPlay receiver had just been re-enabled answered ours 15.0 s
/// late — `400 Bad Request`, empty body — while the same box answered `/info` in
/// milliseconds. At the LAN deadline that arrives as a socket that went quiet,
/// and the user is told the receiver never replied when the receiver said no.
pub const SESSION_READ_TIMEOUT: Duration = Duration::from_secs(20);

/// How often a mirroring session asks the receiver a question it does not need
/// an answer to.
///
/// Mirroring puts no traffic on the control connection, so a session that never
/// asks anything leaves that socket silent for minutes or hours — and silence is
/// what an access point, a firewall or a NAT table reaps a connection over. The
/// reported idle timeouts spread from 30 s to 10 min, so the interval has to be
/// shorter than the smallest of them rather than tuned to one device.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Fails naming both the step and the status, because a 451 on ANNOUNCE and a
    /// 461 on SETUP mean different things to fix.
    pub fn ok(&self, what: &str) -> Result<&Self> {
        if !(200..300).contains(&self.status) {
            bail!(
                "{what} was refused: {} {}{}",
                self.status,
                self.reason,
                refusal_hint(self.status)
            );
        }
        Ok(self)
    }

    /// The plist a mirroring reply carries. A receiver that answers a plist
    /// request with an empty body is refusing, so that is reported separately
    /// rather than becoming a parse error.
    pub fn plist(&self, what: &str) -> Result<Plist> {
        if self.body.is_empty() {
            bail!("{what} answered {} with no body", self.status);
        }
        Plist::parse(&self.body)
            .map_err(|error| anyhow::anyhow!("{what} reply is not a plist: {error}"))
    }
}

/// What a refusal has in common with the user, not with the protocol.
///
/// A 403 is a decision about the *client*, not about the request: macOS' AirPlay
/// receiver answers 403 to an unpaired sender and 200 to the same request once
/// it has been let in, and its RAOP service answers 403 to everything until the
/// sender is paired on the AirPlay port. A bare "403 Forbidden" reads as a
/// broken request, so the message says what to change instead. A 400 on the
/// session SETUP is the receiver's own timing out, which is worth saying out
/// loud because waiting and retrying is the fix.
pub fn refusal_hint(status: u16) -> &'static str {
    match status {
        403 => concat!(
            "（接收端拒绝了这台设备。若接收端设了密码：请在设备页选它的「AirPlay 镜」条目并完成配对；",
            "「音频」条目（RAOP）不接受配对码，音频请随镜像会话发送。若「允许访问」仅限当前用户，",
            "请在 macOS 的「系统设置 → 通用 → 隔空投送与接力 → AirPlay 接收器」里放开）"
        ),
        400 => concat!(
            "（接收端读懂了请求，但不开始这次会话。macOS 的 AirPlay 接收器刚开关过、镜像服务还没就绪时，",
            "会等十几秒再这样拒绝；稍等片刻重试即可）"
        ),
        _ => "",
    }
}

/// The socket plus the HAP frame cipher, when pair-verify has switched one on.
///
/// Read and write go through the same [`HapSession`] behind a lock because the
/// two directions share one object but not one counter, and every handle cloned
/// off this connection — the pacer included — has to advance the same stream.
struct Wire {
    stream: TcpStream,
    session: Arc<Mutex<Option<HapSession>>>,
}

impl Wire {
    fn duplicate(&self) -> Result<Self> {
        Ok(Self {
            stream: self.stream.try_clone().context("clone control socket")?,
            session: Arc::clone(&self.session),
        })
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| io::Error::other("the control cipher lock was poisoned"))?;
        let Some(session) = guard.as_mut() else {
            return self.stream.read(buf);
        };
        loop {
            if !session.plain().is_empty() {
                let taken = session.plain().len().min(buf.len());
                buf[..taken].copy_from_slice(&session.plain()[..taken]);
                session.consume(taken);
                return Ok(taken);
            }
            let mut raw = [0u8; 8192];
            let got = self.stream.read(&mut raw)?;
            if got == 0 {
                return Ok(0);
            }
            session
                .absorb(&raw[..got])
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| io::Error::other("the control cipher lock was poisoned"))?;
        match guard.as_mut() {
            Some(session) => {
                let framed = session.seal(buf);
                self.stream.write_all(&framed)?;
                Ok(buf.len())
            }
            None => self.stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// One live control connection plus its request sequence number.
pub struct Control {
    writer: Wire,
    reader: BufReader<Wire>,
    session: Arc<Mutex<Option<HapSession>>>,
    /// Shared with [`Pacer`] so the keepalive and the requests on this handle
    /// never put the same CSeq on the wire twice.
    cseq: Arc<AtomicU32>,
    host: String,
    port: u16,
}

/// The control connection's two halves, held somewhere other than [`Control`].
///
/// A mirroring session spends its whole life sending pictures down a different
/// socket, so keeping this one alive cannot be driven by frame arrival: a static
/// screen produces no frames at all, and the connection the network is watching
/// would go quiet exactly when nothing is happening. It gets its own thread,
/// which needs handles that outlive a borrow of the session.
pub struct Pacer {
    writer: Wire,
    reader: BufReader<Wire>,
    cseq: Arc<AtomicU32>,
}

impl Pacer {
    /// One `OPTIONS` and its reply, on the thread that keeps the connection alive.
    ///
    /// The reply is read here even though nothing in the sender wants it. An
    /// answer left in the buffer is one more byte the receiver wrote and nobody
    /// took, and a session long enough piles up enough of them to close the
    /// receive window — at which point the receiver can no longer answer, which
    /// it reports as a control connection it has lost.
    pub fn beat(&mut self) -> Result<()> {
        let seq = self.cseq.fetch_add(1, Ordering::Relaxed) + 1;
        let identity = crate::airplay::identity::current();
        let ua = crate::airplay::identity::user_agent(AIRPLAY_USER_AGENT, identity);
        let mut message =
            format!("OPTIONS / RTSP/1.0\r\nCSeq: {seq}\r\nUser-Agent: {ua}\r\n");
        for (name, value) in crate::airplay::identity::controller_headers(identity) {
            message.push_str(&format!("{name}: {value}\r\n"));
        }
        message.push_str("Content-Length: 0\r\n\r\n");
        self.writer
            .write_all(message.as_bytes())
            .context("send keepalive")?;
        // Bounded by the connection's read deadline: a receiver that has stopped
        // answering costs one beat, and the caller turns that into one log line.
        read_response(&mut self.reader)
            .context("read keepalive reply")?
            .context("the receiver closed the control connection")?;
        Ok(())
    }
}

impl Control {
    pub fn connect(host: &str, port: u16) -> Result<Self> {
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr).with_context(|| format!("connect to {addr}"))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .context("set read timeout")?;
        stream.set_nodelay(true).context("set TCP_NODELAY")?;
        let session = Arc::new(Mutex::new(None));
        let writer = Wire {
            stream: stream.try_clone().context("clone control socket")?,
            session: Arc::clone(&session),
        };
        Ok(Self {
            writer,
            reader: BufReader::new(Wire { stream, session: Arc::clone(&session) }),
            session,
            cseq: Arc::new(AtomicU32::new(0)),
            host: host.to_string(),
            port,
        })
    }

    /// Choose how long this connection waits for one reply.
    ///
    /// Both handles get it: the connection is written through one clone and read
    /// through the other, and the deadline is a property of the handle doing the
    /// read. Setting only the writer's — as this first did against an iMac —
    /// leaves a deliberately patient request dying at the old 5 s deadline.
    pub fn read_deadline(&self, timeout: Duration) -> Result<()> {
        self.writer
            .stream
            .set_read_timeout(Some(timeout))
            .context("set write-side read timeout")?;
        self.reader
            .get_ref()
            .stream
            .set_read_timeout(Some(timeout))
            .context("set read-side read timeout")
    }

    /// Switch the whole connection to HAP encryption, as pair-verify requires
    /// once M3 has been accepted.
    ///
    /// Everything written after this call — request lines and headers included
    /// — is framed and sealed, and everything read is decrypted before parsing.
    /// The pair-verify exchange itself has to complete in the clear; that is why
    /// this is a separate step rather than a constructor argument.
    pub fn enable_encryption(&self, write_key: [u8; 32], read_key: [u8; 32]) -> Result<()> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow::anyhow!("the control cipher lock was poisoned"))?;
        if session.is_some() {
            bail!("the control channel is already encrypted");
        }
        *session = Some(HapSession::new(write_key, read_key));
        Ok(())
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// This end of the connection, which the AirPlay 2 SETUP payload lists so
    /// the receiver knows which interface the timing peer is on.
    pub fn local_addr_ip(&self) -> Option<String> {
        self.writer
            .stream
            .local_addr()
            .ok()
            .map(|address| address.ip().to_string())
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// OPTIONS * RTSP/1.0 - the RAOP dialect.
    pub fn rtsp(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Response> {
        self.request("RTSP/1.0", method, uri, headers, body)
    }

    /// POST /setup HTTP/1.1 - the mirroring dialect.
    pub fn http(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Response> {
        self.request("HTTP/1.1", method, path, headers, body)
    }

    /// Hands out the keepalive half of this connection.
    ///
    /// The caller owns the returned [`Pacer`] and is the only reader on the
    /// socket while it lives: dropping it before the session sends `TEARDOWN` is
    /// what keeps two threads from taking bytes off one stream and leaving a
    /// half-read reply in front of the next one.
    pub fn pacer(&self) -> Result<Pacer> {
        Ok(Pacer {
            writer: self.writer.duplicate()?,
            reader: BufReader::new(self.reader.get_ref().duplicate()?),
            cseq: Arc::clone(&self.cseq),
        })
    }

    fn request(
        &mut self,
        version: &str,
        method: &str,
        uri: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Response> {
        let seq = self.cseq.fetch_add(1, Ordering::Relaxed) + 1;
        // With an identity in force it is this connection's, so the caller's own
        // name is not also sent: two `User-Agent` lines report two senders.
        let identity = crate::airplay::identity::current();
        let mut headers: Vec<(&str, String)> = headers
            .iter()
            .filter(|(name, _)| {
                identity.is_none() || !name.eq_ignore_ascii_case("user-agent")
            })
            .map(|(name, value)| (*name, value.clone()))
            .collect();
        if let Some(identity) = identity {
            headers.push(("User-Agent", identity.user_agent.clone()));
            headers.extend(crate::airplay::identity::controller_headers(Some(identity)));
        }
        let mut message = format!("{method} {uri} {version}\r\nCSeq: {seq}\r\n");
        for (name, value) in &headers {
            message.push_str(&format!("{name}: {value}\r\n"));
        }
        message.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

        let step = format!("{method} {uri}");
        tracing::debug!(
            "-> {method} {uri} {version} ({} bytes body)\n{}",
            body.len(),
            join_headers(&headers)
        );
        self.writer
            .write_all(message.as_bytes())
            .with_context(|| format!("send {step}"))?;
        self.writer
            .write_all(body)
            .with_context(|| format!("send {step} body"))?;
        self.writer.flush()?;

        let response = read_response(&mut self.reader)
            .with_context(|| format!("{step} on {}:{}", self.host, self.port))?
            .ok_or_else(|| anyhow::anyhow!("{}:{} closed before answering {step}", self.host, self.port))?;
        tracing::debug!(
            "<- {} {} ({} bytes body)\n{}",
            response.status,
            response.reason,
            response.body.len(),
            response
                .headers
                .iter()
                .map(|(n, v)| format!("{n}: {v}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        Ok(response)
    }
}

fn join_headers(headers: &[(&str, String)]) -> String {
    headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads one response: leading blank lines and interleaved server requests are
/// skipped, then the status line, headers and exactly Content-Length bytes.
fn read_response(reader: &mut impl BufRead) -> Result<Option<Response>> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let text = line.trim_end_matches(['\r', '\n']).to_string();
        if text.is_empty() {
            continue;
        }
        if !text.starts_with("RTSP/") && !text.starts_with("HTTP/") {
            bail!("expected a status line, got {text:?}");
        }

        let mut parts = text.splitn(3, ' ');
        parts.next();
        let status: u16 = parts
            .next()
            .context("status line has no code")?
            .parse()
            .context("status code is not a number")?;
        let reason = parts.next().unwrap_or_default().to_string();

        let mut headers = Vec::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let name = line.trim_end_matches(['\r', '\n']).to_string();
            if name.is_empty() {
                break;
            }
            if let Some((key, value)) = name.split_once(':') {
                headers.push((key.trim().to_string(), value.trim().to_string()));
            }
        }

        let length: usize = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        if length > 0 {
            reader.read_exact(&mut body)?;
        }
        return Ok(Some(Response {
            status,
            reason,
            headers,
            body,
        }));
    }
}

/// The first number of a key=low-high pair in a Transport header. A value above
/// 0x7FFF is a port that arrived through a signed slot, so it is masked back.
pub fn transport_port(transport: &str, key: &str) -> Option<u16> {
    let value = transport
        .split(';')
        .map(str::trim)
        .find(|part| part.starts_with(&format!("{key}=")))?
        .split_once('=')?
        .1;
    let raw: i64 = value.split('-').next()?.parse().ok()?;
    Some((raw as u64 & 0xFFFF) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// A receiver that answers every request and remembers its CSeq.
    fn receiver(replies: bool) -> (u16, Arc<Mutex<Vec<u32>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server_seen = Arc::clone(&seen);
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            if !replies {
                // Gone before the first byte of the first request is answered.
                drop(stream);
                return;
            }
            let mut reader = BufReader::new(stream);
            loop {
                // One request is its line plus headers until the blank line; the
                // keepalive sends no body, so this is the whole message.
                let mut cseq = None;
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let text = line.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = text.split_once(':') {
                        if name.eq_ignore_ascii_case("cseq") {
                            cseq = value.trim().parse().ok();
                        }
                    }
                }
                let seq = cseq.expect("every request on this connection carries a CSeq");
                server_seen.lock().unwrap().push(seq);
                let reply = format!("RTSP/1.0 200 OK\r\nCSeq: {seq}\r\n\r\n");
                if reader.get_mut().write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        (port, seen, server)
    }

    /// The keepalive shares the connection with the session's own requests, so it
    /// counts from where they left off rather than restarting at one, and it takes
    /// its reply off the socket instead of leaving it unread.
    #[test]
    fn a_pacer_beats_the_control_connection_and_keeps_counting() {
        let (port, seen, server) = receiver(true);
        let mut control = Control::connect("127.0.0.1", port).unwrap();
        control.rtsp("OPTIONS", "/", &[], &[]).unwrap();

        let mut pacer = control.pacer().unwrap();
        pacer.beat().expect("the keepalive reaches the receiver");
        pacer.beat().expect("the keepalive reaches the receiver again");

        // The session's last request goes through the handle the pacer was
        // cloned from, and still gets its answer.
        control
            .rtsp("TEARDOWN", "/", &[], &[])
            .expect("the pacer left the request path intact");

        assert_eq!(seen.lock().unwrap().clone(), vec![1, 2, 3, 4]);
        drop(pacer);
        drop(control);
        let _ = server.join();
    }

    /// A receiver that thinks before it answers, which is what an iMac does to a
    /// mirroring SETUP: measured here at 15.0 s. The deadline that decides whether
    /// the sender hears that answer is the one on the handle the answer is *read*
    /// through, and this connection reads on a different clone than it writes on,
    /// so a raise applied only to the writer leaves a patient request dying at the
    /// old value — which reads as a dead socket rather than a slow receiver.
    #[test]
    fn a_patient_deadline_reaches_the_handle_that_reads_the_reply() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            for stream in listener.incoming().filter_map(Result::ok).take(2) {
                let mut peer = BufReader::new(stream);
                let mut cseq = String::from("0");
                loop {
                    let mut line = String::new();
                    if peer.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let text = line.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = text.split_once(':') {
                        if name.eq_ignore_ascii_case("cseq") {
                            cseq = value.trim().to_string();
                        }
                    }
                }
                thread::sleep(Duration::from_millis(900));
                let reply = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n");
                let _ = peer.get_mut().write_all(reply.as_bytes());
            }
        });

        let mut impatient = Control::connect("127.0.0.1", port).unwrap();
        impatient
            .read_deadline(Duration::from_millis(200))
            .expect("the deadline moves");
        assert!(
            impatient.rtsp("SETUP", "/", &[], &[]).is_err(),
            "a 200 ms deadline must not hear a reply that takes 900 ms"
        );
        drop(impatient);

        // A fresh connection: the late reply to the request above is still sitting
        // on that socket, and reading it here would prove nothing about the deadline.
        let mut patient = Control::connect("127.0.0.1", port).unwrap();
        patient
            .read_deadline(SESSION_READ_TIMEOUT)
            .expect("the session deadline moves");
        patient
            .rtsp("SETUP", "/", &[], &[])
            .expect("the raised deadline must be the one the reader obeys");
        drop(patient);
        let _ = server.join();
    }

    /// A beat is not a beat unless the answer came back. Writing alone reports
    /// success against a receiver that hung up a second ago, and answers nobody
    /// reads pile up until the receiver cannot write any more.
    #[test]
    fn a_beat_fails_when_the_receiver_has_closed() {
        let (port, _seen, _server) = receiver(false);
        let control = Control::connect("127.0.0.1", port).unwrap();
        let mut pacer = control.pacer().unwrap();
        pacer.beat().expect_err("a closed control connection is a failed beat");
    }

    fn answer(status: u16, reason: &str) -> Response {
        Response {
            status,
            reason: reason.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// The two 403s and the one 461 do not mean the same thing, so only the
    /// first carries advice: a locked receiver says 403 to everything, while a
    /// 461 is the receiver objecting to what this sender offered.
    #[test]
    fn a_locked_receiver_is_reported_as_a_setting_to_change() {
        let text = answer(403, "Forbidden")
            .ok("POST /pair-verify")
            .expect_err("403 is not a success")
            .to_string();
        assert!(text.starts_with("POST /pair-verify was refused: 403 Forbidden"), "{text}");
        assert!(text.contains("AirPlay 接收器"), "the message names the setting: {text}");

        let text = answer(461, "Unsupported")
            .ok("ANNOUNCE")
            .expect_err("461 is not a success")
            .to_string();
        assert_eq!(text, "ANNOUNCE was refused: 461 Unsupported", "{text}");
    }
}
