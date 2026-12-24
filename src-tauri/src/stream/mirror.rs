//! Live AirPlay 2 mirroring session: capture → encode → AVCC → the mirror socket.
//!
//! This shares the capture and encoder pumps with [`crate::stream::pipeline`]
//! and parts company with them right after the encoder. Mirroring has no RTP: the
//! handshake names a TCP port, and every coded picture goes down it as
//! [`MirrorWriter`]'s 128-byte header plus an AES-128-CTR encrypted AVCC payload,
//! one keystream for the life of the connection.
//!
//! With audio enabled the session also runs [`crate::stream::mirror_audio`] on
//! the stream 96 ports the receiver named. Its failure is reported but does not
//! end the picture.

use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use crate::airplay::control::{Pacer, KEEPALIVE_INTERVAL};
use crate::airplay::h264::Nal;
use crate::airplay::handshake::MirrorSession;
use crate::airplay::pair_setup::Credentials;
use crate::airplay::mirror::{ntp_now, MediaDialect, MirrorWriter, StreamFraming};
use crate::capture::encoder::VideoEncoder;
use crate::capture::screen::ScreenCapture;
use crate::stream::pipeline::{read_access_units, run_capture_loop, AccessUnit, CaptureClock};
use crate::stream::session::{StreamSettings, StreamStats};

/// How long the connection may go without accepting a single byte before the
/// session is called dead.
///
/// Below this the sender rides the stall out by dropping pictures; above it
/// there is no receiver left to ride out anything for, and the honest thing is
/// to say so instead of letting the stack abort the connection.
const MAX_STALL: Duration = Duration::from_secs(15);

/// How long a receiver gets to prove it is alive before the session is reopened
/// on the next rung of the [`MediaDialect`] ladder.
///
/// A receiver that takes the stream keeps its control connection answering; one
/// that did not understand what it was handed ends the session inside the first
/// seconds of it. That is the whole of what the sender can tell the two apart
/// from its own side, so it is what the ladder is driven by: inside this window,
/// a control connection that stops answering means "try the next shape", after
/// it means "this picture was working and something else took it away".
const SETTLE: Duration = Duration::from_secs(15);

/// What a session attempt came to.
enum Outcome {
    /// The user stopped it, or it ended for a reason another rung would not
    /// answer.
    Done,
    /// The receiver did not take this media shape; reopen on the next rung.
    ///
    /// `byte_stream` says which channel the pictures went over, because that is
    /// what decides which axis of the ladder means anything: a datagram session
    /// never sees the record framing, and a byte stream never sees the datagram
    /// dialect. Spending a session on a rung that cannot reach the receiver's
    /// media is not a retry, it is a second attempt at the identical wire shape.
    Retry { byte_stream: bool },
}

/// Shares the shape of [`crate::stream::session::StreamSession`] so a caller can
/// drive either transport with the same running flag and stats.
pub struct MirrorStream {
    running: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
    /// Which monitor the running session is actually reading. The annotation
    /// overlay has to sit on that one, not on the primary.
    target: Arc<Mutex<Option<CaptureTarget>>>,
}

/// The desktop rectangle the current cast is capturing, in physical pixels —
/// the same coordinate space the duplicator and the window manager use.
#[derive(Debug, Clone)]
pub struct CaptureTarget {
    pub monitor: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Default for MirrorStream {
    fn default() -> Self {
        Self::new()
    }
}

impl MirrorStream {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(Mutex::new(StreamStats::default())),
            target: Arc::new(Mutex::new(None)),
        }
    }

    pub fn running_flag(&self) -> Arc<AtomicBool> {
        self.running.clone()
    }

    /// The monitor the current session reads, or `None` when nothing is casting.
    pub fn target(&self) -> Option<CaptureTarget> {
        self.target.lock().unwrap().clone()
    }

    pub fn stats(&self) -> StreamStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Blocks for the lifetime of the session; run it on a blocking task.
    ///
    /// The session is opened once per rung of the media ladder, and only a rung
    /// the receiver showed it did not take moves to the next: the handshake is
    /// not what the ladder varies. Which axis varies depends on the channel the
    /// handshake chose — the datagram dialects for a `Transport:` session, the
    /// record framing for a byte stream — so a rung that the receiver's media
    /// channel cannot see is skipped rather than spent.
    pub fn start(
        &self,
        host: &str,
        port: u16,
        settings: &StreamSettings,
        auth: Option<Credentials>,
    ) -> Result<()> {
        let dialects = MediaDialect::ladder();
        // A probe against a receiver that costs a restart to lose — 乐播's
        // AirPlay service goes away after a couple of sessions — is a run where
        // the opening rung is worth choosing by hand instead of paying for the
        // ones below it.
        let framings = match std::env::var("AEROSEND_MIRROR_FRAMING").as_deref() {
            Ok("prefixed") => vec![StreamFraming::Prefixed],
            Ok("bare") => vec![StreamFraming::Bare],
            _ => StreamFraming::ladder(),
        };
        if std::env::var("AEROSEND_MIRROR_FRAMING").is_ok() {
            // A pinned rung has to say so: a run whose log does not name the pin
            // cannot later be read as the cell that pin was meant to measure.
            warn!(
                "AEROSEND_MIRROR_FRAMING is in force: this session opens on {} and never moves",
                framings[0].label()
            );
        }
        let mut dialect = 0usize;
        let mut framing = 0usize;
        let more = |dialect: usize, framing: usize| {
            dialect + 1 < dialects.len() || framing + 1 < framings.len()
        };
        let mut byte_stream;
        let mut last_tried = String::new();
        let mut result = self.run_once(
            host,
            port,
            settings,
            auth.as_ref(),
            dialects[dialect],
            framings[framing],
            more(dialect, framing),
        );
        while let Ok(Outcome::Retry { byte_stream: stream }) = result {
            byte_stream = stream;
            last_tried = rung_label(dialects[dialect], framings[framing], byte_stream);
            // Only the axis the receiver's own media channel can see moves: a
            // datagram session never reads the record framing, and a byte stream
            // never reads the datagram dialect.
            let next = if byte_stream {
                (dialect, framing + 1)
            } else {
                (dialect + 1, 0)
            };
            if next.0 >= dialects.len() || next.1 >= framings.len() {
                break;
            }
            info!(
                "The receiver ended the session on {last_tried} media; reopening as {}",
                rung_label(dialects[next.0], framings[next.1], byte_stream)
            );
            dialect = next.0;
            framing = next.1;
            result = self.reopen(
                host,
                port,
                settings,
                auth.as_ref(),
                dialects[dialect],
                framings[framing],
                more(dialect, framing),
            );
        }
        if let Err(e) = &result {
            let text = format!("{e:#}");
            warn!("Mirroring session failed: {text}");
            self.stats.lock().unwrap().error = Some(text);
        }
        if matches!(result, Ok(Outcome::Retry { .. })) {
            let text = format!(
                "接收端在镜像的每一种媒体格式上都在开始画面后结束了会话（{host}:{port}），\
                 最后一种为 {last_tried}；这是接收端不接受这条流，不是发送端没发出去"
            );
            warn!("{text}");
            self.stats.lock().unwrap().error = Some(text);
        }
        self.running.store(false, Ordering::SeqCst);
        result.map(|_| ())
    }

    /// The rung after the first, asked again while the receiver comes back.
    ///
    /// A receiver that has just taken a mirror session away refuses a new control
    /// connection for a moment — measured on 乐播 8.4.32 at about two seconds
    /// after the media socket reset, while the same port went on answering a
    /// connection opened elsewhere on the LAN. The ladder reopens immediately,
    /// so it used to land in that moment and give up on the whole run, reporting
    /// that the receiver refused every media format when it had in fact been
    /// asked about none of them. Only a connection the receiver actively refused
    /// is retried: an answer, or the absence of one, is left as the answer.
    fn reopen(
        &self,
        host: &str,
        port: u16,
        settings: &StreamSettings,
        auth: Option<&Credentials>,
        dialect: MediaDialect,
        framing: StreamFraming,
        may_retry: bool,
    ) -> Result<Outcome> {
        const GRACE: Duration = Duration::from_millis(700);
        const UNTIL: usize = 4;
        let mut attempt = 1;
        loop {
            let result = self.run_once(host, port, settings, auth, dialect, framing, may_retry);
            let refused = match &result {
                Err(error) => refused_connection(error),
                _ => false,
            };
            if !refused {
                return result;
            }
            if attempt >= UNTIL {
                warn!(
                    "the control port at {host}:{port} kept refusing a new connection for \
                     the {UNTIL} attempts after the session ended; the rung was never asked"
                );
                return result;
            }
            attempt += 1;
            info!(
                "the receiver is not accepting a new control connection yet, reopening \
                 in {} ms (attempt {attempt} of {UNTIL})",
                GRACE.as_millis()
            );
            std::thread::sleep(GRACE);
        }
    }

    fn run_once(
        &self,
        host: &str,
        port: u16,
        settings: &StreamSettings,
        auth: Option<&Credentials>,
        dialect: MediaDialect,
        framing: StreamFraming,
        may_retry: bool,
    ) -> Result<Outcome> {
        self.running.store(true, Ordering::SeqCst);
        *self.stats.lock().unwrap() = StreamStats::default();
        *self.target.lock().unwrap() = None;

        // The receiver needs to be told where our retransmission port is before
        // it answers SETUP stream 96, so the socket exists first.
        //
        // `AEROSEND_AP1_ASK_AUDIO` holds that socket for a session with no audio
        // to carry, which asks the stream-96 question without claiming an audio
        // stream anywhere: on 乐播 8.4.32 the asking is what the session waits
        // for, not the answer. Default off, and the AirPlay 2 claim stays the
        // caller's `audio` setting either way.
        let ask_audio = !settings.audio && std::env::var_os("AEROSEND_AP1_ASK_AUDIO").is_some();
        let audio_control = if settings.audio || ask_audio {
            Some(UdpSocket::bind("0.0.0.0:0").context("Failed to bind the mirror audio port")?)
        } else {
            None
        };
        let audio_control_port = match &audio_control {
            Some(socket) => Some(socket.local_addr()?.port()),
            None => None,
        };

        // The version is not known when this fails: the ladder starts with the
        // AirPlay 2 forms and falls back to AirPlay 1, so a message that names a
        // version would tell the user about a stage the session had already left.
        let mut session = MirrorSession::open_with(host, port, audio_control_port, settings.audio, auth)
            .with_context(|| format!("AirPlay 握手失败（{host}:{port}）"))?;
        info!("Mirroring to {:?} on port {}", session.name, session.data_port);

        // Capture first: the encoder geometry has to match the screen that is
        // actually being read. A source that disappeared between discovery and
        // casting falls back to the primary display rather than failing the call.
        let mut capture = match ScreenCapture::for_source(settings.source_selector()) {
            Ok(capture) => capture,
            Err(e) if settings.source_selector().is_some() => {
                warn!(
                    "Capture source {:?} is unavailable ({e:#}); using the primary display",
                    settings.source
                );
                ScreenCapture::new().context("Failed to init screen capture")?
            }
            Err(e) => return Err(e).context("Failed to init screen capture"),
        };

        // A frame count cannot tell a working output from one handing back an
        // all-black surface. Desktop Duplication does exactly that in remote
        // sessions and on some virtual adapters, so judge the first frame and,
        // when it is empty, see whether a GDI copy of the same monitor has a
        // picture before claiming to mirror anything.
        match capture.probe_liveness(100) {
            Ok(Some(verdict)) if verdict.is_blank() => {
                let label = capture.source().label.clone();
                warn!(
                    "{label} duplicated frames are all black ({verdict:?}); \
                     trying a GDI copy of the same monitor"
                );
                let gdi = capture
                    .use_gdi()
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|()| {
                        capture
                            .probe_liveness(150)
                            .map(|verdict| verdict.map(|v| v.is_blank()))
                            .map_err(|e| format!("{e:#}"))
                    });
                match gdi {
                    Ok(Some(false)) => {
                        info!("{label}: GDI BitBlt sees a picture; capturing with it")
                    }
                    Ok(_) => {
                        warn!("{label} shows no picture on either backend; the cast will be black");
                        self.stats.lock().unwrap().capture_blank = true;
                    }
                    Err(e) => {
                        warn!("{label}: GDI fallback failed ({e}); the cast will be black");
                        self.stats.lock().unwrap().capture_blank = true;
                    }
                }
            }
            Ok(Some(_)) => info!(
                "{} has content; capturing with {}",
                capture.source().label,
                capture.backend_name()
            ),
            Ok(None) => warn!(
                "{} produced no frame within 100ms; keeping {}",
                capture.source().label,
                capture.backend_name()
            ),
            Err(e) => warn!("First-frame liveness probe failed: {e:#}"),
        }

        // Publish where the picture is coming from before anything can ask:
        // the annotation overlay positions itself from this.
        let source = capture.source().clone();
        *self.target.lock().unwrap() = Some(CaptureTarget {
            monitor: source.id,
            x: source.x,
            y: source.y,
            width: source.width,
            height: source.height,
        });

        let (screen_w, screen_h) = (capture.width(), capture.height());
        let (mut width, mut height) = settings.resolution.target(screen_w, screen_h);
        let mut fps = settings.fps;
        if let Some(advertised) = session.display {
            info!(
                "Receiver advertises {}x{} at up to {}fps",
                advertised.width, advertised.height, advertised.max_fps
            );
            // Encoding past the geometry the receiver advertised leaves it
            // nothing it can decode: the macOS receiver shows a black screen
            // for a Retina panel's native 3456x2234, while the same desktop
            // scaled inside its advertised 3840x2160 limit displays. Shrink
            // preserving the source aspect ratio instead of clipping one axis.
            let scale = (f64::from(advertised.width) / f64::from(width))
                .min(f64::from(advertised.height) / f64::from(height))
                .min(1.0);
            if scale < 1.0 {
                width = ((f64::from(width) * scale).floor() as u32).max(2);
                height = ((f64::from(height) * scale).floor() as u32).max(2);
            }
            fps = fps.min(advertised.max_fps.max(1));
        }
        // h264 needs even edges, and a receiver that asked for 1080p should not
        // be sent 1081 lines.
        width -= width % 2;
        height -= height % 2;
        info!("Mirroring {screen_w}x{screen_h} as {width}x{height} at {fps}fps");
        self.stats.lock().unwrap().resolution = format!("{width}x{height}");

        let addr = session.mirror_addr();
        // The secret the mirror key is hashed with. A session with no pairing
        // hands over a buffer of zeros, which is the shape 当贝投屏I7 was seen
        // decrypting on screen; `AEROSEND_AP1_NO_ECDH_HASH=1` asks for the other
        // shape — no second input at all — for a receiver that zeroes it
        // differently, and `stream_keys` reads an empty slice as that request.
        let ecdh: &[u8] = if std::env::var_os("AEROSEND_AP1_NO_ECDH_HASH").is_some() {
            &[]
        } else {
            &session.shared_secret
        };
        // A receiver that negotiated media in a `Transport:` header takes the
        // picture as datagrams. The endpoint is held here rather than moved into
        // the writer because its second socket belongs to the negotiation: the
        // transport promised the receiver a port to answer on, and closing it
        // would take that promise back.
        let video_udp = session.video_udp.take();
        let over_datagrams = video_udp.is_some();
        let writer = match video_udp.as_ref() {
            Some(udp) => MirrorWriter::connect_udp(
                udp.data
                    .try_clone()
                    .context("cannot take over the mirror RTP socket")?,
                udp.peer,
                &session.aes_key,
                ecdh,
                &session.connection_id.to_string(),
                session.encrypt_video,
                &session.eiv,
                Arc::clone(&session.media),
                dialect,
            )
            .with_context(|| format!("mirror data channel to {}", udp.peer))?,
            None => MirrorWriter::connect(
                &addr,
                &session.aes_key,
                ecdh,
                &session.connection_id.to_string(),
                session.encrypt_video,
                session.video_key,
                session.timeline_id,
                Arc::clone(&session.media),
                framing,
                &session.eiv,
            )
            .with_context(|| format!("mirror data connection to {addr}"))?,
        };

        // A receiver that did not understand the stream it was handed says so
        // inside the first seconds of it: a byte stream by refusing the write, a
        // datagram by going quiet on the control connection it no longer has a
        // session for. Either signal raises this flag, and `start` reopens the
        // session on the next rung the receiver's own channel can see.
        let escalate = may_retry.then(|| Arc::new(AtomicBool::new(false)));
        let settle = Instant::now() + SETTLE;

        let mut encoder = VideoEncoder::new(
            screen_w,
            screen_h,
            width,
            height,
            fps,
            settings.bitrate,
            settings.encoder,
        );
        encoder.start().context("Failed to start video encoder")?;
        let encoder_stdout = encoder
            .take_stdout()
            .context("Video encoder has no stdout")?;

        let running = self.running.clone();
        let stats = self.stats.clone();
        let clock: CaptureClock = Arc::new(Mutex::new(VecDeque::new()));
        let (au_tx, au_rx) = mpsc::sync_channel::<AccessUnit>(4);

        let reader = {
            let running = running.clone();
            let clock = clock.clone();
            std::thread::spawn(move || {
                read_access_units(encoder_stdout, &running, &au_tx, &clock);
                info!("Video encoder reader exited");
            })
        };
        let sender = {
            let running = running.clone();
            let stats = stats.clone();
            let escalate = escalate.clone();
            std::thread::spawn(move || {
                send_frames(
                    writer,
                    &au_rx,
                    &running,
                    &stats,
                    (screen_w, screen_h),
                    (width, height),
                    over_datagrams,
                    escalate,
                    settle,
                );
            })
        };

        // Streaming the screen without its sound is the worse failure, so an
        // audio problem leaves the pictures alone and only surfaces in the log
        // and in a stalled audio counter.
        //
        // The two AirPlay dialects put different payloads behind the same stream
        // number — ALAC sealed with the pairing secret against AAC sealed with
        // the FairPlay key — so the session says which one it negotiated and
        // each gets its own pump.
        let audio = match (
            session.audio.take(),
            session.audio_ports.take(),
            audio_control,
        ) {
            (Some(stream), _, _) => {
                info!(
                    "AirPlay 2 screen audio negotiated: receiver ports {:?}",
                    stream.receiver
                );
                Some(crate::stream::ap2_audio::spawn(
                    host.to_string(),
                    stream,
                    session.timeline_id,
                    session.media.clone(),
                    running.clone(),
                    stats.clone(),
                ))
            }
            (None, Some(ports), Some(control)) => {
                info!("Mirror audio negotiated: ports {ports:?}");
                Some(crate::stream::mirror_audio::spawn(
                    host.to_string(),
                    ports,
                    control,
                    session.aes_key,
                    session.eiv,
                    session.encrypt_video,
                    running.clone(),
                    stats.clone(),
                ))
            }
            (None, None, Some(_)) => {
                warn!("The receiver did not negotiate mirrored audio; continuing with video only");
                None
            }
            _ => None,
        };

        // A mirroring session puts no traffic on the receiver's control
        // connection, and a connection the network sees as idle is a connection
        // an access point or a firewall is free to reap. When the receiver loses
        // it, it ends the session and closes the mirror socket that is still
        // carrying frames — which the user sees as a picture that stopped on its
        // own. So the control connection asks a question of its own accord for
        // as long as the session runs.
        //
        // `AEROSEND_NO_CONTROL_KEEPALIVE=1` is the A/B arm: a receiver that dies
        // when a request arrives mid-stream is separated from one that dies on
        // the picture.
        // A receiver that did not understand the stream it was handed says so by
        // ending the session, and for a datagram the control connection is the
        // only channel still answering afterwards: a datagram has no write that
        // can be refused, so the media side can never report it. Inside the settle
        // window that silence is read as "not this dialect", and the session is
        // stopped here so `start` can reopen it on the next rung.
        let keepalive = if std::env::var_os("AEROSEND_NO_CONTROL_KEEPALIVE").is_some() {
            None
        } else {
            Some(spawn_keepalive(
                session.control.pacer().context("mirror control keepalive")?,
                &running,
                escalate.clone(),
                settle,
            )?)
        };
        run_capture_loop(&mut capture, &mut encoder, &clock, &running, &stats, fps);
        info!("Capture pump stopped; tearing down mirroring");
        *self.target.lock().unwrap() = None;

        // Closing stdin makes ffmpeg flush and exit, which ends the reader and
        // through it the writer; the session is only torn down once both are done.
        encoder.stop().ok();
        self.running.store(false, Ordering::SeqCst);
        let _ = reader.join();
        let _ = sender.join();
        // Joined before `TEARDOWN` because it owns a read half of the same
        // socket: two readers would leave a half-read reply in front of the
        // answer this session's last request is about to wait for.
        if let Some(keepalive) = keepalive {
            let _ = keepalive.join();
        }
        if let Some(audio) = audio {
            match audio.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => warn!("Mirror audio ended: {e:#}"),
                Err(_) => warn!("Mirror audio thread panicked"),
            }
        }

        session.teardown();
        let s = stats.lock().unwrap();
        info!(
            "Mirroring session ended: {} frames captured, {} pictures sent, {} stalled at the \
             socket, {} audio frames, {:.2} MB audio",
            s.frames_captured,
            s.access_units_sent,
            s.frames_stalled,
            s.audio_frames_sent,
            s.audio_bytes_sent as f64 / 1_000_000.0
        );
        drop(s);
        Ok(match escalate {
            Some(flag) if flag.load(Ordering::SeqCst) => {
                info!(
                    "The receiver ended the session inside the first {} seconds of {} media",
                    SETTLE.as_secs(),
                    rung_label(dialect, framing, !over_datagrams)
                );
                Outcome::Retry { byte_stream: !over_datagrams }
            }
            _ => Outcome::Done,
        })
    }
}

/// Beats the control connection until the session stops.
///
/// On its own thread rather than inside [`send_frames`]: a still screen makes the
/// encoder produce nothing, and a keepalive that rides on frame arrival would go
/// quiet during exactly the pause that a network reads as an idle connection.
///
/// `escalate` is the ladder's hand: when it is given, a control connection that
/// stops answering before `settle` has the session stopped and the flag raised, so
/// the caller reopens it on the next media dialect instead of holding a black
/// screen open.
fn spawn_keepalive(
    mut pacer: Pacer,
    running: &Arc<AtomicBool>,
    escalate: Option<Arc<AtomicBool>>,
    settle: Instant,
) -> Result<JoinHandle<()>> {
    let flag = Arc::clone(running);
    std::thread::Builder::new()
        .name("mirror-keepalive".to_string())
        .spawn(move || {
            // A first beat straight away, so a receiver already gone is in the
            // log at the start of the session rather than five seconds into it.
            let mut due = Instant::now();
            let mut broken = false;
            let mut misses = 0u32;
            while flag.load(Ordering::SeqCst) {
                let now = Instant::now();
                if now < due {
                    std::thread::sleep((due - now).min(Duration::from_millis(200)));
                    continue;
                }
                due = Instant::now() + KEEPALIVE_INTERVAL;
                if let Err(e) = pacer.beat() {
                    // One line, then silence: a socket that will not answer is
                    // not going to start, and a warning every five seconds would
                    // bury the log entry that says why the session ended.
                    misses += 1;
                    if !broken {
                        broken = true;
                        warn!("The mirroring control connection stopped answering: {e:#}");
                    }
                    // A connection the peer took away is the receiver saying it
                    // is gone, and one rung of the ladder is spent the moment it
                    // is heard. A beat that merely timed out is not: macOS has
                    // been seen thinking for fifteen seconds and then drawing the
                    // picture, so that one costs two misses in a row before the
                    // sender calls it dead and reopens on the next dialect.
                    if let Some(escalate) = &escalate {
                        if (gone_after_one_miss(&e) || misses >= 2) && Instant::now() < settle {
                            escalate.store(true, Ordering::SeqCst);
                            flag.store(false, Ordering::SeqCst);
                        }
                    }
                } else {
                    broken = false;
                    misses = 0;
                }
            }
        })
        .context("start the mirror keepalive thread")
}

/// Writes coded pictures to one mirroring connection until the session ends.
///
/// `escalate`/`settle` are the ladder's hand on this, the byte-stream side: a
/// receiver that closes the connection inside the settle window is read as "not
/// this framing" and the session reopens on the next rung, while a datagram
/// session cannot report it at all and is judged by its control connection in
/// [`spawn_keepalive`].
fn send_frames(
    mut writer: MirrorWriter,
    au_rx: &Receiver<AccessUnit>,
    running: &AtomicBool,
    stats: &Arc<Mutex<StreamStats>>,
    source: (u32, u32),
    output: (u32, u32),
    over_datagrams: bool,
    escalate: Option<Arc<AtomicBool>>,
    settle: Instant,
) {
    // A refusal before the window closes is the receiver's own answer about the
    // shape it was handed; after it the picture was working and something else
    // took the connection away, which no other rung would answer either. Only a
    // connection the peer took away counts: any other IO failure is ours to
    // report, not the receiver's opinion of the wire shape.
    let refused = |what: &str, error: &anyhow::Error| -> bool {
        let Some(flag) = escalate.as_ref() else {
            return false;
        };
        if over_datagrams || !gone_after_one_miss(error) || Instant::now() >= settle {
            return false;
        }
        warn!("The receiver ended the mirroring session on {what}: {error:#}");
        flag.store(true, Ordering::SeqCst);
        running.store(false, Ordering::SeqCst);
        true
    };
    let mut codec: Option<(Vec<u8>, Vec<u8>)> = None;
    let mut window_start = Instant::now();
    let mut window_units = 0u64;
    let mut window_bytes = 0u64;
    // `HORIZON_SEND_TRACE=1` prints the interval between pictures leaving the
    // socket. Even pacing is what a display can show evenly, and this is the
    // only place in the sender that can see it: not the capture tick, not the
    // encoder's opinion of itself.
    let trace = std::env::var_os("HORIZON_SEND_TRACE").is_some();
    let mut last_wire = Instant::now();
    let mut wire_count = 0u64;
    let mut wire_sum_ms = 0.0f64;
    let mut wire_min_ms = f64::MAX;
    let mut wire_max_ms = 0.0f64;

    let mut last_heartbeat = Instant::now();
    let media_heartbeat = std::env::var_os("AEROSEND_NO_MEDIA_HEARTBEAT").is_none();
    let mut said_sizes = false;
    let mut said_drop = false;
    while running.load(Ordering::SeqCst) {
        if media_heartbeat && last_heartbeat.elapsed() >= Duration::from_secs(1) {
            if let Err(e) = writer.write_heartbeat() {
                if !refused("heartbeat", &e) {
                    fail(stats, "mirror heartbeat", &format!("{e:#}"));
                }
                return;
            }
            last_heartbeat = Instant::now();
        }
        let au = match au_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(au) => au,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        // The stall clock is read on every pass, including the passes that
        // encode nothing. A receiver that stopped taking data used to be
        // discovered by the local stack giving up on the connection, which
        // surfaced as `os error 10053` and ended the session.
        if let Err(e) = writer.pump() {
            if !refused("video write", &e) {
                fail(stats, "mirror video write", &format!("{e:#}"));
            }
            return;
        }
        if writer.stalled_for() >= MAX_STALL {
            fail(
                stats,
                "mirror video write",
                &format!(
                    "接收端 {} 秒未接收任何数据，网络已中断或接收端已关闭",
                    MAX_STALL.as_secs()
                ),
            );
            return;
        }

        let (sps, pps, picture) = split_parameter_sets(&au.nalus);
        if let (Some(sps), Some(pps)) = (sps, pps) {
            if codec.as_ref() != Some(&(sps.clone(), pps.clone())) {
                // The receiver rebuilds every key frame from this, so parameter
                // sets the encoder changed mid-session have to be re-announced.
                if let Err(e) = writer.write_codec_config(&sps, &pps, source, output, ntp_now()) {
                    if !refused("codec config", &e) {
                        fail(stats, "codec config", &format!("{e:#}"));
                    }
                    return;
                }
                codec = Some((sps, pps));
            }
        }
        if picture.is_empty() {
            continue;
        }

        let unsplittable = writer.unsplittable;
        match writer.write_video(&picture, ntp_now()) {
            Err(e) => {
                if !refused("video write", &e) {
                    fail(stats, "mirror video write", &format!("{e:#}"));
                }
                return;
            }
            // A prefixed session returns `false` for two opposite reasons, and
            // the session's whole verdict is which one it was. The queue being
            // full is the receiver not reading; a picture that cannot fit one
            // sealed record at all is us throwing away our own key frame.
            // Counting the second as the first is what let a session that never
            // put an IDR on the wire read as one the receiver starved.
            Ok(false) => {
                if writer.unsplittable != unsplittable {
                    if !said_drop {
                        said_drop = true;
                        warn!(
                            "a {} byte picture does not fit one sealed prefixed record (the limit \
                             is {} bytes); it is dropped, the receiver never saw this key frame",
                            picture.len(),
                            u16::MAX as usize - 128 - 16
                        );
                    }
                    continue;
                }
                // The socket is full: this picture is dropped rather than queued
                // behind the backlog, because the next IDR arrives within a couple
                // of seconds and a short run of artifacts beats a dead session.
                let mut s = stats.lock().unwrap();
                s.frames_stalled += 1;
                if s.frames_stalled == 1 {
                    warn!(
                        "The receiver is not taking data; {} bytes queued, dropping new frames",
                        writer.queued()
                    );
                }
                continue;
            }
            Ok(true) => {}
        }

        // The one question a prefixed session cannot answer from its own log is
        // whether a whole key frame ever fit inside a record. If it did not, the
        // receiver's decoder never had a picture to start from, and no amount of
        // accepted bytes will ever paint.
        if !said_sizes {
            said_sizes = true;
            info!(
                "the largest picture so far is {} bytes; {} left as several records, {} could not fit one \
                 sealed record at all (the limit for a prefixed record is {} bytes)",
                writer.largest_picture,
                writer.split_pictures,
                writer.unsplittable,
                u16::MAX as usize - 128
            );
        }

        let mut s = stats.lock().unwrap();
        s.latency_ms = Instant::now()
            .duration_since(au.captured_at)
            .as_secs_f64()
            * 1000.0;
        s.access_units_sent += 1;
        window_units += 1;
        // The writer counts everything it has put on the socket, headers
        // included, so the window sees the difference since the last picture.
        let delta = writer.bytes - s.bytes_sent;
        s.bytes_sent = writer.bytes;
        window_bytes += delta;
        if trace {
            let gap_ms = last_wire.elapsed().as_secs_f64() * 1000.0;
            last_wire = Instant::now();
            wire_count += 1;
            wire_sum_ms += gap_ms;
            wire_min_ms = wire_min_ms.min(gap_ms);
            wire_max_ms = wire_max_ms.max(gap_ms);
            if wire_count % 100 == 0 {
                eprintln!(
                    "send wire window: {} frames gap min {:.1} avg {:.1} max {:.1} ms",
                    wire_count,
                    wire_min_ms,
                    wire_sum_ms / wire_count as f64,
                    wire_max_ms
                );
                wire_min_ms = f64::MAX;
                wire_max_ms = 0.0;
                wire_sum_ms = 0.0;
                wire_count = 0;
            }
        }
        if window_start.elapsed() >= Duration::from_secs(1) {
            let secs = window_start.elapsed().as_secs_f64();
            s.fps = window_units as f64 / secs;
            s.bitrate_mbps = window_bytes as f64 * 8.0 / secs / 1_000_000.0;
            window_start = Instant::now();
            window_units = 0;
            window_bytes = 0;
        }
    }
}

/// The rung the user is told about, named by the axis the receiver's media
/// channel can actually see: a byte stream never reads a datagram dialect, and a
/// datagram never carries a record framing.
fn rung_label(dialect: MediaDialect, framing: StreamFraming, byte_stream: bool) -> String {
    if byte_stream {
        framing.label().to_string()
    } else {
        dialect.label()
    }
}

/// A closed mirror socket ends the session; a receiver cannot be fed in silence.
fn fail(stats: &Arc<Mutex<StreamStats>>, what: &str, why: &str) {
    let text = format!("{what} failed: {why}");
    warn!("{text}");
    stats.lock().unwrap().error = Some(text);
}

/// Splits a coded picture into its parameter sets and the slices that follow them.
fn split_parameter_sets(nalus: &[Nal]) -> (Option<Vec<u8>>, Option<Vec<u8>>, Vec<Nal>) {
    let mut sps = None;
    let mut pps = None;
    let mut picture = Vec::new();
    for nal in nalus {
        match nal.nal_type() {
            crate::airplay::h264::NalType::Sps => sps = Some(nal.data.clone()),
            crate::airplay::h264::NalType::Pps => pps = Some(nal.data.clone()),
            _ => picture.push(nal.clone()),
        }
    }
    (sps, pps, picture)
}

/// Whether a failure is only the receiver not being at its control port yet.
///
/// The connection error arrives wrapped in whatever context the handshake added,
/// so the kind has to be looked for down the whole chain rather than at the top.
fn refused_connection(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<std::io::Error>()
            .map(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
            .unwrap_or(false)
    })
}

/// Whether one missed control beat already proves the receiver is gone.
///
/// The ladder spends a rung on it, so this is the difference between a receiver
/// that ended the session and one that is only slow: an aborted or refused
/// connection is the peer speaking, a timeout is the sender giving up on it.
fn gone_after_one_miss(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .map(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::NotConnected
            )
        })
        .unwrap_or(false)
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplay::h264::NalType;

    fn nal(header: u8, rest: &[u8]) -> Nal {
        let mut data = vec![header];
        data.extend_from_slice(rest);
        Nal { data }
    }

    #[test]
    fn parameter_sets_leave_the_picture() {
        let nalus = vec![nal(0x67, &[1, 2]), nal(0x68, &[3]), nal(0x65, &[4, 5, 6])];
        let (sps, pps, picture) = split_parameter_sets(&nalus);
        assert_eq!(sps.unwrap(), vec![0x67, 1, 2]);
        assert_eq!(pps.unwrap(), vec![0x68, 3]);
        // The receiver prepends the parameter sets itself, so a picture that kept
        // them would double them up in front of every key frame.
        assert_eq!(picture.len(), 1);
        assert_eq!(picture[0].nal_type(), NalType::SliceIdr);
    }

    #[test]
    fn a_picture_without_parameter_sets_is_left_alone() {
        let nalus = vec![nal(0x41, &[9])];
        let (sps, pps, picture) = split_parameter_sets(&nalus);
        assert!(sps.is_none() && pps.is_none());
        assert_eq!(picture.len(), 1);
    }

    /// The window after a session is the receiver being away from its port, not
    /// answering a question about the media, so only that one gets another ask.
    #[test]
    fn only_a_refused_connection_is_retried() {
        let refused = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connect",
        ));
        assert!(refused_connection(&refused));

        // The handshake wraps the connection error, so the kind is not at the top.
        let wrapped = refused.context("AirPlay 握手失败");
        assert!(
            refused_connection(&wrapped),
            "a refusal still has to read as a refusal once the handshake names it"
        );

        for kind in [
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::BrokenPipe,
        ] {
            let error = anyhow::Error::new(std::io::Error::new(kind, "send keepalive"));
            assert!(
                !refused_connection(&error),
                "{kind:?} is the receiver answering, and must not be re-asked"
            );
        }
    }

    /// A rung the receiver answered by taking the connection away is a real
    /// answer about the media, so it moves the ladder along instead of repeating.
    #[test]
    fn a_connection_the_peer_took_away_ends_the_rung_at_once() {
        for kind in [
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::BrokenPipe,
        ] {
            let error = anyhow::Error::new(std::io::Error::new(kind, "send keepalive"));
            assert!(gone_after_one_miss(&error), "{kind:?} is the receiver speaking");
        }
    }

    /// A receiver that is only thinking has refused nothing — macOS has been seen
    /// taking fifteen seconds and then drawing the picture — so slowness alone
    /// must not burn a rung.
    #[test]
    fn a_slow_answer_is_not_a_dead_receiver() {
        for kind in [std::io::ErrorKind::TimedOut, std::io::ErrorKind::WouldBlock] {
            let error = anyhow::Error::new(std::io::Error::new(kind, "read keepalive reply"));
            assert!(!gone_after_one_miss(&error), "{kind:?} is only slowness");
        }
    }
}

