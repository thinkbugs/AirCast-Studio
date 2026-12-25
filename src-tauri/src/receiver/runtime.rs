//! The receivers this app owns: bind, advertise, accept, and hand frames to
//! whichever preview window asks for them.
//!
//! The engines in `super::airplay`, `super::browser` and `super::dlna` know
//! nothing about Tauri. This module is the shell around them, and it is
//! deliberately the same shape as the sending side's `MirrorStream`: one
//! Mutex-held runtime per transport, idempotent start, counters that are
//! cumulative for the lifetime of that receiver.
//!
//! AirPlay and the browser sender feed the same 24-byte frame message, so each
//! owns one `FrameHub` and a preview attaches to whichever transport it is
//! watching. DLNA is the opposite shape: the controller names a URL and this
//! side plays it, so its runtime owns a player rather than a frame channel.

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, Response as IpcResponse};

use super::airplay::mdns::Advert;
use super::airplay::mirror::VideoFrame;
use super::airplay::session::{
    Config as AirplayConfig, Receiver as AirplayReceiver, SessionReport, Stats as AirplayStats,
};
use super::browser::{BrowserMirrorConfig, BrowserMirrorReceiver, BROWSER_MIRROR_PORT};
use super::discovery::primary_interface;
use super::dlna::{Dmr, DmrConfig};
use super::player::Phase;

/// The port the renderer's description and control endpoints listen on. Fixed so
/// a controller that saved this device keeps finding it at the same address
/// after a restart; a clash falls back to an ephemeral one.
const DMR_HTTP_PORT: u16 = 8290;

/// Frames a preview can fall behind before they are discarded. A drop leaves a
/// hole in the reference chain, and an AirPlay sender emits its only IDR when
/// the mirror connection opens, so a hole is not recoverable mid-session: this
/// queue absorbs a webview hiccup, and the preview bounds latency by painting
/// only the newest decoded frame.
const FRAME_QUEUE: usize = 16;

/// A join buffer may hold four seconds of 1080p H.264; a run that outgrows
/// either cap is dropped whole, because a run without its IDR cannot be decoded.
const JOIN_FRAMES: usize = 120;
const JOIN_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub struct Receivers {
    airplay: Mutex<Option<AirplayRuntime>>,
    browser: Mutex<Option<BrowserRuntime>>,
    dlna: Mutex<Option<DlnaRuntime>>,
}

struct AirplayRuntime {
    advert: Advert,
    stats: Arc<AirplayStats>,
    stop: Arc<AtomicBool>,
    receiver: Arc<AirplayReceiver>,
    thread: Option<JoinHandle<()>>,
    last: Arc<Mutex<Option<SessionReport>>>,
    frames: Arc<FrameHub>,
}

/// The browser sender is a second, independent mirror channel: same frames,
/// different socket. It owns its own hub so a preview's drop count stays
/// attributable to the transport it is actually watching.
struct BrowserRuntime {
    receiver: BrowserMirrorReceiver,
    frames: Arc<FrameHub>,
    name: String,
    token: String,
    address: Ipv4Addr,
}

/// The renderer owns a player, not a frame channel: the controller names a URL
/// and this machine plays it, so there is nothing to preview.
struct DlnaRuntime {
    dmr: Dmr,
}

/// Everything the receiving page draws. The engine numbers are cumulative for
/// the receiver's lifetime, so "frames" keeps climbing across sessions while the
/// preview only ever sees the current one.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverStatus {
    pub name: String,
    /// `<MAC>@<name>` — the RAOP service instance.
    pub service: String,
    pub host: String,
    pub address: String,
    pub port: u16,
    pub connected: bool,
    pub packets: u64,
    pub frames: u64,
    pub seconds: f64,
    pub missing: u64,
    pub resend_requests: u64,
    pub volume_db: f32,
    pub last_peer: Option<String>,
    pub last_codec: Option<String>,
    pub paired: bool,
    pub fairplay: bool,
    pub mirroring: bool,
    pub mirror_frames: u64,
    pub mirror_keyframes: u64,
    pub mirror_bytes: u64,
    pub mirror_width: u32,
    pub mirror_height: u32,
    pub mirror_latency_ms: f64,
    pub mirror_latency_max_ms: f64,
    pub mirror_drift_ms: f64,
    pub mirror_drift_max_ms: f64,
    pub mirror_gap_max_ms: f64,
    pub mirror_gap_avg_ms: f64,
    pub mirror_pipeline_ms: f64,
    pub mirror_drops: u64,
}

/// What the receiving page shows for the browser sender. `code` is the token the
/// extension must put in its URL; `url` is the whole thing, ready to paste.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatus {
    pub name: String,
    pub listening: bool,
    pub port: u16,
    pub address: String,
    pub code: String,
    pub url: String,
    pub connected: bool,
    pub peer: Option<String>,
    pub frames: u64,
    pub keyframes: u64,
    pub video_bytes: u64,
    pub audio_bytes: u64,
    pub width: u32,
    pub height: u32,
    /// Frames the preview could not keep up with, counted here rather than by
    /// the engine: on this transport the webview is the only consumer.
    pub drops: u64,
}

/// What the receiving page shows for the DLNA renderer. There is no frame
/// counter: the controller named a URL and the player is busy with it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DlnaStatus {
    pub name: String,
    pub location: String,
    pub port: u16,
    pub phase: String,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub uri: Option<String>,
    pub error: Option<String>,
}

impl AirplayRuntime {
    fn status(&self) -> ReceiverStatus {
        let snapshot = self.stats.snapshot();
        let last = self.last.lock().ok().and_then(|last| last.clone());
        ReceiverStatus {
            name: self.advert.name.clone(),
            service: self.advert.service(),
            host: self.advert.host(),
            address: self.advert.address.to_string(),
            port: self.advert.port,
            connected: snapshot.in_session,
            packets: snapshot.packets,
            frames: snapshot.frames,
            seconds: snapshot.frames as f64 / 44_100.0,
            missing: snapshot.missing,
            resend_requests: snapshot.resend_requests,
            volume_db: snapshot.volume_milli as f32 / 1000.0,
            last_peer: last
                .as_ref()
                .and_then(|report| report.peer.map(|peer| peer.to_string())),
            last_codec: last.map(|report| report.codec),
            paired: snapshot.paired,
            fairplay: snapshot.fairplay,
            mirroring: snapshot.mirroring,
            mirror_frames: snapshot.mirror_frames,
            mirror_keyframes: snapshot.mirror_keyframes,
            mirror_bytes: snapshot.mirror_bytes,
            mirror_width: snapshot.mirror_width,
            mirror_height: snapshot.mirror_height,
            mirror_latency_ms: micros_to_millis(snapshot.mirror_latency_us, snapshot.mirror_frames),
            mirror_latency_max_ms: snapshot.mirror_latency_max_us as f64 / 1_000.0,
            mirror_drift_ms: micros_to_millis(snapshot.mirror_drift_us, snapshot.mirror_frames),
            mirror_drift_max_ms: snapshot.mirror_drift_max_us as f64 / 1_000.0,
            mirror_gap_max_ms: snapshot.mirror_gap_max_us as f64 / 1_000.0,
            mirror_gap_avg_ms: micros_to_millis(snapshot.mirror_gap_us, snapshot.mirror_frames),
            mirror_pipeline_ms: micros_to_millis(
                snapshot.mirror_pipeline_us,
                snapshot.mirror_frames,
            ),
            mirror_drops: self.frames.drops(),
        }
    }
}

impl Receivers {
    pub fn start(&self, name: &str, port: u16) -> Result<ReceiverStatus, String> {
        let mut slot = self.lock()?;
        if let Some(runtime) = slot.as_ref() {
            return Ok(runtime.status());
        }

        let frames = Arc::new(FrameHub::new());
        let sink_frames = Arc::clone(&frames);
        let bind = |port: u16| {
            let sink = Arc::clone(&sink_frames);
            AirplayReceiver::bind(AirplayConfig {
                name: name.to_string(),
                port,
                frame_sink: Some(Arc::new(move |frame: VideoFrame| sink.send(&frame))),
                ..AirplayConfig::default()
            })
        };
        // A preferred port keeps the advertised address stable across restarts;
        // if something else (another receiver on this machine) owns it, the
        // receiver still starts and reports the port it actually bound.
        let explain = |error: &crate::receiver::error::CastError, suffix: String| {
            let detail = crate::receiver::discovery::last_socket_error()
                .map(|detail| format!("；网络诊断：{detail}"))
                .unwrap_or_default();
            format!("无法启动 AirPlay 接收：{error}{suffix}{detail}")
        };
        let receiver = match bind(port) {
            Ok(receiver) => receiver,
            Err(first) if port != 0 => bind(0).map_err(|error| {
                explain(&error, format!("（端口 {port} 上已有一次失败：{first}）"))
            })?,
            Err(error) => return Err(explain(&error, String::new())),
        };
        let advert = receiver.advert().clone();
        let stats = Arc::new(AirplayStats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let last = Arc::new(Mutex::new(None));
        let receiver = Arc::new(receiver);

        let thread_receiver = Arc::clone(&receiver);
        let thread_stats = Arc::clone(&stats);
        let thread_stop = Arc::clone(&stop);
        let thread_last = Arc::clone(&last);
        let thread = thread::Builder::new()
            .name("airplay-receiver".into())
            .spawn(move || loop {
                match thread_receiver.accept_until(Arc::clone(&thread_stats), &thread_stop) {
                    Ok(Some(report)) => {
                        if let Ok(mut last) = thread_last.lock() {
                            *last = Some(report);
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        if thread_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        tracing::warn!("AirPlay receiver: {error}");
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            })
            .map_err(|error| format!("无法启动 AirPlay 线程：{error}"))?;

        let runtime = AirplayRuntime {
            advert,
            stats,
            stop,
            receiver,
            thread: Some(thread),
            last,
            frames,
        };
        let status = runtime.status();
        *slot = Some(runtime);
        Ok(status)
    }

    pub fn stop(&self) -> Result<(), String> {
        let runtime = self.lock()?.take();
        if let Some(mut runtime) = runtime {
            runtime.stop.store(true, Ordering::Relaxed);
            runtime.receiver.disconnect();
            if let Some(thread) = runtime.thread.take() {
                let _ = thread.join();
            }
        }
        Ok(())
    }

    pub fn status(&self) -> Option<ReceiverStatus> {
        self.airplay
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(AirplayRuntime::status))
    }

    /// Names this receiver advertises. The sender's discovery must not list
    /// this machine as one of its own receivers.
    pub fn advertised_names(&self) -> Vec<String> {
        let Ok(slot) = self.airplay.lock() else {
            return Vec::new();
        };
        let Some(runtime) = slot.as_ref() else {
            return Vec::new();
        };
        vec![
            format!(
                "{}._airplay._tcp.local.",
                runtime.advert.airplay_service()
            ),
            format!("{}._raop._tcp.local.", runtime.advert.service()),
        ]
    }

    /// Where this receiver listens. The RAOP entry of our own advertisement is
    /// reported under the receiver model ("AppleTV3,2"), not our name, so the
    /// address is the reliable way to recognise ourselves in a device list.
    pub fn advertised_endpoint(&self) -> Option<(String, u16)> {
        let slot = self.airplay.lock().ok()?;
        slot.as_ref()
            .map(|runtime| (runtime.advert.address.to_string(), runtime.advert.port))
    }

    pub fn attach_preview(&self, owner: String, channel: Channel<IpcResponse>) -> Result<(), String> {
        let slot = self.lock()?;
        match slot.as_ref() {
            Some(runtime) => {
                runtime.frames.attach(owner, channel);
                Ok(())
            }
            None => Err("请先开启接收".to_string()),
        }
    }

    pub fn detach_preview(&self, owner: &str) {
        if let Ok(slot) = self.airplay.lock() {
            if let Some(runtime) = slot.as_ref() {
                runtime.frames.detach(owner);
            }
        }
    }

    // ---------------------------------------------------------- browser sender

    /// Open the WebSocket channel the browser extension streams into. `token`
    /// comes from disk so a saved address in the extension survives a restart.
    pub fn start_browser(&self, name: &str, token: String) -> Result<BrowserStatus, String> {
        let mut slot = self.lock_browser()?;
        if let Some(runtime) = slot.as_ref() {
            return Ok(runtime.status());
        }

        let frames = Arc::new(FrameHub::new());
        let sink_frames = Arc::clone(&frames);
        let receiver = BrowserMirrorReceiver::start(
            BrowserMirrorConfig {
                address: Ipv4Addr::UNSPECIFIED,
                port: BROWSER_MIRROR_PORT,
                name: name.to_string(),
                token: Some(token.clone()),
                // AeroSend serves files on its own transfer port but not the
                // library API the extension's media panel calls, so there is no
                // hub port to advertise.
                hub_port: None,
            },
            Arc::new(move |frame: VideoFrame| sink_frames.send(&frame)),
        )
        .map_err(|error| {
            // `CastError::Io` is as specific as this error type gets, and the
            // operator is the one who can do something about it: the extension
            // only ever dials this one port, so a failure here is nearly always
            // another receiver already holding it.
            format!(
                "无法启动浏览器投屏接收：{error}。{BROWSER_MIRROR_PORT} 端口多半已被本机的另一个接收端占用（会议白板，或还开着的另一个 AirCast Studio），先关掉它再试。"
            )
        })?;

        let mut address = primary_interface();
        if address.is_unspecified() {
            address = Ipv4Addr::LOCALHOST;
        }
        let runtime = BrowserRuntime {
            receiver,
            frames,
            name: name.to_string(),
            token,
            address,
        };
        let status = runtime.status();
        *slot = Some(runtime);
        Ok(status)
    }

    pub fn stop_browser(&self) -> Result<(), String> {
        let runtime = self.lock_browser()?.take();
        if let Some(runtime) = runtime {
            runtime.receiver.stop();
        }
        Ok(())
    }

    pub fn browser_status(&self) -> Option<BrowserStatus> {
        self.browser
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(BrowserRuntime::status))
    }

    pub fn attach_browser_preview(
        &self,
        owner: String,
        channel: Channel<IpcResponse>,
    ) -> Result<(), String> {
        let slot = self.lock_browser()?;
        match slot.as_ref() {
            Some(runtime) => {
                runtime.frames.attach(owner, channel);
                Ok(())
            }
            None => Err("请先开启浏览器投屏接收".to_string()),
        }
    }

    pub fn detach_browser_preview(&self, owner: &str) {
        if let Ok(slot) = self.browser.lock() {
            if let Some(runtime) = slot.as_ref() {
                runtime.frames.detach(owner);
            }
        }
    }

    /// Ask a connected sender for an IDR. A preview that fell behind cannot
    /// recover from a delta, and this sender emits keyframes on request.
    pub fn request_browser_keyframe(&self) -> Result<(), String> {
        let slot = self.lock_browser()?;
        match slot.as_ref() {
            Some(runtime) => {
                runtime.receiver.request_keyframe();
                Ok(())
            }
            None => Err("浏览器投屏接收未开启".to_string()),
        }
    }

    // ---------------------------------------------------------------- renderer

    /// Become a UPnP media renderer: announce over SSDP and play whatever URL a
    /// control point names. The picture is the player's own window, not a
    /// preview, because the bytes never pass through this process's decoder.
    /// `bounds` is the monitor that window should cover, when the operator chose one.
    pub fn start_dlna(
        &self,
        name: &str,
        bounds: Option<(i32, i32, i32, i32)>,
    ) -> Result<DlnaStatus, String> {
        let mut slot = self.lock_dlna()?;
        if let Some(runtime) = slot.as_ref() {
            if let Some(rect) = bounds {
                let _ = runtime.dmr.video_bounds(rect);
            }
            return Ok(runtime.status());
        }
        let mut config = DmrConfig {
            friendly_name: name.to_string(),
            // A stable port keeps `LOCATION` — and a controller's bookmark of
            // this renderer — valid across a restart.
            port: DMR_HTTP_PORT,
            ..DmrConfig::default()
        };
        let dmr = match Dmr::start(config.clone()) {
            Ok(dmr) => dmr,
            // Another renderer on this machine owns the port. Losing DLNA over a
            // port clash is not worth the argument, so take what the OS offers.
            Err(first) => {
                config.port = 0;
                Dmr::start(config).map_err(|error| {
                    format!("无法启动 DLNA 接收：{error}（端口 {DMR_HTTP_PORT} 上已有一次失败：{first}）")
                })?
            }
        };
        // The window is born hidden, so placing it now means the first video
        // appears already on the right screen instead of jumping there.
        if let Some(rect) = bounds {
            let _ = dmr.video_bounds(rect);
        }
        let runtime = DlnaRuntime { dmr };
        let status = runtime.status();
        *slot = Some(runtime);
        Ok(status)
    }

    pub fn hide_dlna(&self) -> Result<(), String> {
        let slot = self.lock_dlna()?;
        let runtime = slot.as_ref().ok_or_else(|| "DLNA 渲染器未开启".to_string())?;
        runtime
            .dmr
            .hide_video()
            .map_err(|e| format!("无法收起 DLNA 画面：{e}"))
    }

    pub fn stop_dlna(&self) -> Result<(), String> {
        let runtime = self.lock_dlna()?.take();
        if let Some(mut runtime) = runtime {
            runtime.dmr.stop();
        }
        Ok(())
    }

    pub fn dlna_status(&self) -> Option<DlnaStatus> {
        self.dlna
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(DlnaRuntime::status))
    }

    /// Move a running renderer's video window onto another screen. Nothing to
    /// move while the renderer is offline, and that is not an error.
    pub fn dlna_bounds(&self, rect: (i32, i32, i32, i32)) -> Result<(), String> {
        let slot = self.lock_dlna()?;
        if let Some(runtime) = slot.as_ref() {
            runtime.dmr.video_bounds(rect).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Option<AirplayRuntime>>, String> {
        self.airplay.lock().map_err(|_| "接收状态已损坏".to_string())
    }

    fn lock_browser(&self) -> Result<std::sync::MutexGuard<'_, Option<BrowserRuntime>>, String> {
        self.browser
            .lock()
            .map_err(|_| "接收状态已损坏".to_string())
    }

    fn lock_dlna(&self) -> Result<std::sync::MutexGuard<'_, Option<DlnaRuntime>>, String> {
        self.dlna.lock().map_err(|_| "接收状态已损坏".to_string())
    }
}

impl BrowserRuntime {
    fn status(&self) -> BrowserStatus {
        let snapshot = self.receiver.status();
        BrowserStatus {
            name: self.name.clone(),
            listening: snapshot.listening,
            port: snapshot.port,
            address: format!("{}:{}", self.address, snapshot.port),
            code: self.token.clone(),
            url: format!(
                "ws://{}:{}/stream?token={}",
                self.address, snapshot.port, self.token
            ),
            connected: snapshot.connected,
            peer: snapshot.peer,
            frames: snapshot.frames,
            keyframes: snapshot.keyframes,
            video_bytes: snapshot.video_bytes,
            audio_bytes: snapshot.audio_bytes,
            width: snapshot.width,
            height: snapshot.height,
            drops: self.frames.drops(),
        }
    }
}

impl DlnaRuntime {
    fn status(&self) -> DlnaStatus {
        let state = self.dmr.state();
        DlnaStatus {
            name: self.dmr.info().friendly_name.clone(),
            location: self.dmr.info().location.clone(),
            port: self.dmr.info().port,
            phase: phase_label(state.phase).to_string(),
            position: state.position,
            duration: state.duration,
            volume: state.volume,
            uri: state.uri,
            error: state.error.or_else(|| self.dmr.ssdp_error().map(str::to_string)),
        }
    }
}

fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::Loading => "loading",
        Phase::Playing => "playing",
        Phase::Paused => "paused",
        Phase::Stopped => "stopped",
        Phase::Ended => "ended",
        Phase::Error => "error",
    }
}

/// Short enough to paste into an extension, long enough that guessing it across
/// a whole LAN is pointless. Derived from the clock, the pid and the thread so
/// two receivers started at the same instant still differ.
fn cast_code() -> String {
    use std::hash::{Hash, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    format!("{:06}", hasher.finish() % 1_000_000)
}

/// The browser token outlives a receiver restart, so an address saved inside the
/// extension keeps working after the app is closed or updated.
pub fn browser_token(app: &tauri::AppHandle) -> String {
    use tauri::Manager;

    let Ok(dir) = app.path().app_config_dir() else {
        return cast_code();
    };
    let path = dir.join("browser-token");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let token = raw.trim();
        if token.len() == 6 && token.bytes().all(|byte| byte.is_ascii_digit()) {
            return token.to_string();
        }
    }
    let token = cast_code();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, &token);
    token
}

fn micros_to_millis(sum_us: u64, count: u64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    sum_us as f64 / count as f64 / 1_000.0
}

// --------------------------------------------------------------- preview hub

/// One preview owns the hub at a time. Attach records the owner token; detach
/// only clears a matching token, because a preview that is being replaced
/// re-attaches while the previous instance's cleanup is still in flight.
struct FrameHub {
    state: Arc<FrameState>,
}

struct FrameState {
    slot: Mutex<FrameSlot>,
    ready: Condvar,
    closed: AtomicBool,
    dropped: AtomicU64,
}

#[derive(Default)]
struct FrameSlot {
    owner: Option<String>,
    channel: Option<Channel<IpcResponse>>,
    queue: VecDeque<Vec<u8>>,
    /// A frame was dropped since the last delivery; the next message tells the
    /// preview that its reference chain has a hole.
    lost: bool,
    /// Contiguous messages from the newest IDR to the newest frame, headers
    /// included. A preview that attaches mid-stream has no other entry point:
    /// AirPlay sends its opening IDR once, when the mirror connection starts.
    join: VecDeque<Vec<u8>>,
    join_bytes: usize,
    replay: VecDeque<Vec<u8>>,
}

impl FrameHub {
    fn new() -> Self {
        let state = Arc::new(FrameState {
            slot: Mutex::new(FrameSlot::default()),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        });

        // Delivery runs here, never on the receiver's socket thread: a webview
        // that stops draining must not stall the network read loop.
        let worker = Arc::clone(&state);
        thread::Builder::new()
            .name("frame-forward".into())
            .spawn(move || {
                let mut slot = match worker.slot.lock() {
                    Ok(slot) => slot,
                    Err(_) => return,
                };
                loop {
                    if worker.closed.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut message = match slot.replay.pop_front() {
                        Some(message) => message,
                        None => match slot.queue.pop_front() {
                            Some(message) => message,
                            None => {
                                slot = match worker.ready.wait(slot) {
                                    Ok(slot) => slot,
                                    Err(_) => break,
                                };
                                continue;
                            }
                        },
                    };
                    let Some(channel) = slot.channel.clone() else {
                        slot.queue.clear();
                        slot.replay.clear();
                        continue;
                    };
                    // The first frame after a hole carries bit 2, unless it is
                    // itself an IDR: a keyframe restarts the reference chain.
                    if slot.lost {
                        slot.lost = false;
                        if message[1] & 1 == 0 {
                            message[1] |= 4;
                        }
                    }
                    drop(slot);
                    let _ = channel.send(IpcResponse::new(message));
                    slot = match worker.slot.lock() {
                        Ok(slot) => slot,
                        Err(_) => break,
                    };
                }
            })
            .ok();

        Self { state }
    }

    fn attach(&self, owner: String, channel: Channel<IpcResponse>) {
        if let Ok(mut slot) = self.state.slot.lock() {
            slot.owner = Some(owner);
            slot.channel = Some(channel);
            slot.queue.clear();
            slot.replay = slot.join.clone();
            slot.lost = false;
            self.state.ready.notify_one();
        }
    }

    fn detach(&self, owner: &str) {
        if let Ok(mut slot) = self.state.slot.lock() {
            if slot.owner.as_deref() == Some(owner) {
                slot.owner = None;
                slot.channel = None;
                slot.queue.clear();
                slot.replay.clear();
            }
        }
    }

    fn send(&self, frame: &VideoFrame) {
        let Ok(mut slot) = self.state.slot.lock() else {
            return;
        };
        let message = frame_message(frame);
        if frame.keyframe {
            slot.join.clear();
            slot.join_bytes = 0;
        }
        if frame.keyframe || !slot.join.is_empty() {
            slot.join_bytes += message.len();
            slot.join.push_back(message.clone());
            if slot.join.len() > JOIN_FRAMES || slot.join_bytes > JOIN_BYTES {
                slot.join.clear();
                slot.join_bytes = 0;
            }
        }
        if slot.channel.is_none() {
            return;
        }
        if slot.queue.len() >= FRAME_QUEUE && slot.replay.is_empty() {
            slot.queue.pop_front();
            slot.lost = true;
            self.state.dropped.fetch_add(1, Ordering::Relaxed);
        }
        slot.queue.push_back(message);
        self.state.ready.notify_one();
    }

    fn drops(&self) -> u64 {
        self.state.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for FrameHub {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Relaxed);
        self.state.ready.notify_all();
    }
}

/// ```text
/// 0 u8 kind (1 = H.264 Annex B) | 1 u8 flags (bit 0: keyframe, bit 1: pts is
/// sender wall clock, bit 2: a frame was dropped just before this one)
/// 4 u64 pts_us | 12 u16 width | 14 u16 height | 16 u32 payload length
/// 24 payload
/// ```
fn frame_message(frame: &VideoFrame) -> Vec<u8> {
    let width = frame.width.min(u16::MAX as u32) as u16;
    let height = frame.height.min(u16::MAX as u32) as u16;
    let mut body = Vec::with_capacity(24 + frame.data.len());
    body.push(1);
    body.push(u8::from(frame.keyframe) | if frame.wallclock { 2 } else { 0 });
    body.extend_from_slice(&[0, 0]);
    body.extend_from_slice(&frame.pts_us.to_le_bytes());
    body.extend_from_slice(&width.to_le_bytes());
    body.extend_from_slice(&height.to_le_bytes());
    body.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
    body.extend_from_slice(&[0, 0, 0, 0]);
    body.extend_from_slice(&frame.data);
    body
}

// ------------------------------------------------------------- settings file

/// Persisted receiver identity. Kept out of `settings.json` because sending and
/// receiving are separate roles with separate lifetimes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverSettings {
    pub name: String,
    /// Preferred RTSP port; 0 asks the OS. A busy port falls back to an
    /// ephemeral one rather than refusing to start.
    pub port: u16,
}

impl Default for ReceiverSettings {
    fn default() -> Self {
        Self {
            name: "AirCast Studio".to_string(),
            port: 5000,
        }
    }
}
