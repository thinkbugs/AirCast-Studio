use crate::airplay::discovery::{mirror_endpoints, DiscoveredDevice};
use crate::airplay::pair_store::PairStore;
use crate::capture::monitors::CaptureSource;
use crate::config;
use crate::stream::{StreamSettings, StreamStats};
use crate::AppState;
use serde::Serialize;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State};
use tracing::{error, info};

/// How long the receiver gets to answer before the card is called dead.
///
/// Two measurements on the same phone set this. A port that is listening answers
/// a cold SYN in 4–180 ms, so the probe is never waiting on a live receiver;
/// a port that is *not* listening takes 2.3–3.1 s to return its refusal, because
/// Android rejects slowly. A deadline under that cannot hear the difference and
/// reports "nobody is listening" as "the host went quiet" — which is a different
/// thing for the operator to go and fix, so the probe waits for the answer the
/// network actually gives.
const REACH_TIMEOUT: Duration = Duration::from_secs(4);

/// Why the advert's port did not take the connection, in the two shapes the
/// operator can act on differently.
#[derive(Debug)]
enum Unreachable {
    /// The host answered that nothing is behind the port: the receiver app has
    /// exited or moved to the background — and a phone app that is opened again
    /// usually rebinds a different port, so the advert is stale twice over.
    Refused,
    /// The host never answered: it is asleep, off this network, or gone.
    Silent(String),
}

/// Whether the port the advert named is actually listening.
///
/// An mDNS advert outlives the app behind it: a TV box or phone that puts its
/// receiver in the background keeps publishing for a while, and the first thing
/// the user learns about it is a socket error. Asking costs one packet.
fn reachable(host: &str, port: u16) -> Result<(), Unreachable> {
    let addr = match (host, port).to_socket_addrs() {
        Ok(mut addrs) => addrs.next(),
        Err(e) => return Err(Unreachable::Silent(format!("无法解析接收端地址 {host}：{e}"))),
    };
    let Some(addr) = addr else {
        return Err(Unreachable::Silent(format!(
            "无法解析接收端地址 {host}"
        )));
    };
    TcpStream::connect_timeout(&addr, REACH_TIMEOUT)
        .map(|_| ())
        .map_err(|e| match e.kind() {
        // 10061 on Windows, ECONNREFUSED everywhere else.
        std::io::ErrorKind::ConnectionRefused => Unreachable::Refused,
        _ => Unreachable::Silent(e.to_string()),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamStatsResponse {
    pub fps: f64,
    /// Measured video bitrate in megabits per second.
    pub bitrate: f64,
    pub latency: f64,
    pub resolution: String,
    pub codec: String,
    /// The session carries audio only: `_raop._tcp` is the speaker transport.
    pub audio_only: bool,
    pub duration: u64,
    pub frames_captured: u64,
    pub frames_dropped: u64,
    /// Pictures dropped because the receiver stopped taking them, as opposed to
    /// `frames_dropped`, which is the local encoder backlog.
    pub frames_stalled: u64,
    pub bytes_sent: u64,
    pub audio_frames_sent: u64,
    /// The captured surface was all black when the session opened.
    pub capture_blank: bool,
    pub running: bool,
    pub error: Option<String>,
}

impl StreamStatsResponse {
    fn new(s: &StreamStats, running: bool, mirror: bool) -> Self {
        Self {
            fps: s.fps,
            bitrate: s.bitrate_mbps,
            latency: s.latency_ms,
            resolution: s.resolution.clone(),
            codec: if mirror {
                "H.264 (AirPlay 2)".to_string()
            } else {
                "L16 / 44.1 kHz".to_string()
            },
            audio_only: !mirror,
            duration: 0,
            frames_captured: s.frames_captured,
            frames_dropped: s.frames_dropped,
            frames_stalled: s.frames_stalled,
            bytes_sent: s.bytes_sent,
            audio_frames_sent: s.audio_frames_sent,
            capture_blank: s.capture_blank,
            running,
            error: s.error.clone(),
        }
    }
}

/// When the current session began, for the elapsed-time readout.
static SESSION_STARTED: std::sync::LazyLock<Mutex<Option<Instant>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));
type Mutex<T> = std::sync::Mutex<T>;

/// Which of the two AirPlay transports the running session uses. They share one
/// port on the receiver and differ only in what the sender does after `RECORD`,
/// so the choice is made once at start and the stats readout follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Raop,
    Mirror,
}

static TRANSPORT: std::sync::LazyLock<Mutex<Option<Transport>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

/// The device the operator picked, by the id discovery handed to the frontend.
///
/// Its host and port are read off the record rather than cut out of the id: an
/// IPv6 receiver's id is `fe80::7268:72d1:7d24:7000:airplay`, and splitting that
/// on `:` leaves a "host" of `fe80` and a session that dies in name resolution.
pub(crate) fn found_device(device_id: &str, state: &AppState) -> Option<DiscoveredDevice> {
    state
        .discovered_devices
        .lock()
        .ok()?
        .iter()
        .find(|device| device.id == device_id)
        .cloned()
}

/// The per-user config directory, where the pairing identities live.
pub(crate) fn pair_store(app: &AppHandle) -> Result<PairStore, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("找不到应用配置目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    Ok(PairStore::new(&dir))
}

#[tauri::command]
pub async fn stream_start(
    device_id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let device = found_device(&device_id, &state).ok_or("设备已不在列表中，请重新扫描后重试")?;
    // The advert is not the receiver: check that a port answers before the user
    // is told a session is starting, and retire the card that turns out to be
    // dead. A mirror card gets a second chance on the ports the same receiver
    // advertises under its other service name, because an Android app has been
    // measured carrying its mirror module on one port while advertising another.
    let endpoints = {
        let known = state
            .discovered_devices
            .lock()
            .map(|devices| devices.clone())
            .unwrap_or_default();
        if device.mirrors_screen() {
            mirror_endpoints(&device, &known)
        } else {
            vec![(device.host.clone(), device.port)]
        }
    };
    let probed = {
        let endpoints = endpoints.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut failures = Vec::new();
            for (host, port) in &endpoints {
                match reachable(host, *port) {
                    Ok(()) => return (Some((host.clone(), *port)), failures),
                    Err(reason) => failures.push((host.clone(), *port, reason)),
                }
            }
            (None, failures)
        })
        .await
    };
    let (live, failures) = match probed {
        Ok(outcome) => outcome,
        Err(join_error) => return Err(join_error.to_string()),
    };
    let (host, port) = match live {
        Some(endpoint) => {
            if endpoint.0 != device.host || endpoint.1 != device.port {
                info!(
                    "{} mirrors on {}:{}, the port of its other advert (the card names {}:{})",
                    device.name, endpoint.0, endpoint.1, device.host, device.port
                );
            }
            endpoint
        }
        None => {
            if let Ok(mut devs) = state.discovered_devices.lock() {
                devs.retain(|d| d.id != device.id);
            }
            let tried = failures
                .iter()
                .map(|(host, port, _)| format!("{host}:{port}"))
                .collect::<Vec<_>>()
                .join("、");
            let refused = matches!(failures.first(), Some((_, _, Unreachable::Refused)));
            let advice = if refused {
                format!(
                    "{} 没有在 {tried} 监听：接收端明确拒绝了这些端口，说明它的投屏页面已经\
                     退出或切到了后台。这类应用每次重新打开还会换一个新端口，所以请在接收端重新打开\
                     投屏页面，再回到这里重新扫描。这张卡片已经移除。",
                    device.name
                )
            } else {
                let why = match failures.first() {
                    Some((_, _, Unreachable::Silent(why))) => why.clone(),
                    _ => String::new(),
                };
                format!(
                    "{} 在 {tried} 一直没有回应（{why}）。接收端多半息屏了、离线了或和这台\
                     电脑不在同一个网络，不是它拒绝了投屏。请确认它亮着屏并连在同一个 Wi-Fi，\
                     再回到这里重新扫描。这张卡片已经移除。",
                    device.name
                )
            };
            return Err(advice);
        }
    };
    // A pairing for this device is what decides between the HAP exchange and
    // the legacy one. Reading it here keeps the session thread from touching
    // the config file.
    let auth = pair_store(&app)?.get(&device.id).map_err(|e| format!("{e:#}"))?;

    let transport = if device.mirrors_screen() {
        Transport::Mirror
    } else {
        Transport::Raop
    };
    let (running, busy) = match transport {
        Transport::Mirror => (state.mirror.running_flag(), state.session.running_flag()),
        Transport::Raop => (state.session.running_flag(), state.mirror.running_flag()),
    };
    if running.load(Ordering::SeqCst) || busy.load(Ordering::SeqCst) {
        return Err("已有投屏会话在运行".to_string());
    }

    let settings = state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    if transport == Transport::Raop && !settings.audio {
        return Err(
            "该设备是 AirPlay 扬声器（RAOP），只承载音频；\
             请先在设置中开启系统声音再投送"
                .to_string(),
        );
    }
    info!("Connecting to {host}:{port} with {settings:?} over {transport:?}");
    running.store(true, Ordering::SeqCst);
    *TRANSPORT.lock().unwrap() = Some(transport);
    *SESSION_STARTED.lock().unwrap() = Some(Instant::now());

    match transport {
        Transport::Mirror => {
            let session = state.mirror.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(e) = session.start(&host, port, &settings, auth) {
                    error!("Mirroring session ended with an error: {e:#}");
                }
                running.store(false, Ordering::SeqCst);
            });
        }
        Transport::Raop => {
            let session = state.session.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(e) = session.start(&host, port, &settings) {
                    error!("Stream session ended with an error: {e:#}");
                }
                running.store(false, Ordering::SeqCst);
            });
        }
    }

    Ok(())
}

#[tauri::command]
pub async fn stream_stop(state: State<'_, AppState>) -> Result<(), String> {
    info!("Stopping stream");
    *SESSION_STARTED.lock().unwrap() = None;
    *TRANSPORT.lock().unwrap() = None;
    state.session.stop();
    state.mirror.stop();
    Ok(())
}

#[tauri::command]
pub async fn get_stream_stats(state: State<'_, AppState>) -> Result<StreamStatsResponse, String> {
    let transport = *TRANSPORT.lock().unwrap();
    let (stats, running) = match transport {
        Some(Transport::Mirror) => (state.mirror.stats(), state.mirror.running_flag()),
        _ => (state.session.stats(), state.session.running_flag()),
    };
    let mut resp = StreamStatsResponse::new(
        &stats,
        running.load(Ordering::SeqCst),
        transport == Some(Transport::Mirror),
    );
    if let Some(started) = *SESSION_STARTED.lock().unwrap() {
        resp.duration = started.elapsed().as_secs();
    }
    Ok(resp)
}

#[tauri::command]
pub async fn get_stream_settings(state: State<'_, AppState>) -> Result<StreamSettings, String> {
    Ok(state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .clone())
}

/// Single entry point for encoder and transport choices; the values are saved
/// for the next run and apply to the next connection.
#[tauri::command]
pub async fn set_stream_settings(
    settings: StreamSettings,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if settings.fps == 0 || settings.fps > 120 {
        return Err("帧率必须在 1 到 120 之间".to_string());
    }
    if !(500_000..=40_000_000).contains(&settings.bitrate) {
        return Err("码率必须在 0.5 到 40 Mbps 之间".to_string());
    }

    info!("Stream settings updated: {settings:?}");
    if let Err(e) = config::save(&app, &settings) {
        error!("Could not persist settings: {e}");
    }
    *state.settings.lock().map_err(|e| e.to_string())? = settings;
    Ok(())
}

/// The monitors a cast can be pointed at. An installed virtual-display adapter
/// that is not connected yet contributes nothing, which is the honest answer.
#[tauri::command]
pub async fn list_capture_sources() -> Result<Vec<CaptureSource>, String> {
    crate::capture::monitors::list().map_err(|e| format!("{e:#}"))
}

/// Which H.264 encoders the ffmpeg build on this machine really provides.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncoderStatus {
    pub ffmpeg: String,
    pub x264: bool,
    pub nvenc: bool,
    pub qsv: bool,
    pub videotoolbox: bool,
}

static ENCODER_STATUS: std::sync::LazyLock<Mutex<Option<EncoderStatus>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

#[tauri::command]
pub async fn get_encoder_status() -> Result<EncoderStatus, String> {
    // Copy the cached value out first: an `if let` scrutinee keeps its mutex
    // guard alive through the whole statement, including a future else branch.
    let cached = ENCODER_STATUS.lock().unwrap().clone();
    if let Some(cached) = cached {
        return Ok(cached);
    }
    let status = tauri::async_runtime::spawn_blocking(probe_encoders)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| {
            error!("{e}");
            e
        })?;
    *ENCODER_STATUS.lock().unwrap() = Some(status.clone());
    Ok(status)
}

fn probe_encoders() -> Result<EncoderStatus, String> {
    let probe = crate::capture::encoder::probe_encoders()?;
    Ok(EncoderStatus {
        ffmpeg: probe.ffmpeg,
        x264: probe.x264,
        nvenc: probe.nvenc,
        qsv: probe.qsv,
        videotoolbox: probe.videotoolbox,
    })
}

#[cfg(test)]
mod tests {
    use super::reachable;
    use std::io::Write;
    use std::net::TcpListener;

    /// A receiver whose port answers is the one worth starting a session for.
    #[test]
    fn a_listening_port_is_reachable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"RTSP/1.0 200 OK\r\n\r\n").unwrap();
        });
        assert!(reachable("127.0.0.1", port).is_ok());
        accepted.join().unwrap();
    }

    /// The refused case is the one the user sees as `os error 10061`, and the
    /// message has to name what to do about it rather than repeat the socket.
    /// It is also the case a 1.5 s deadline misreports: Android takes 2.3–3.1 s
    /// to send the refusal, so the probe has to be the one that waits.
    #[test]
    fn a_port_with_nothing_behind_it_is_reported_as_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(
            matches!(reachable("127.0.0.1", port), Err(super::Unreachable::Refused)),
            "a port nobody is listening on is refused, not silent"
        );
    }

    /// A host that never answers is the other advice: check the network, not the
    /// app. Loopback port 1 answers with a refusal, so the silence has to come
    /// from an address that is not there at all.
    #[test]
    fn a_host_that_never_answers_is_reported_as_silent() {
        match reachable("240.0.0.1", 7000) {
            Err(super::Unreachable::Silent(reason)) => assert!(!reason.is_empty()),
            other => panic!("an unroutable address is not a refusal: {other:?}"),
        }
    }
}
