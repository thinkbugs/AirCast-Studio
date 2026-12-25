//! Commands behind the receiving page: start/stop each receiver — AirPlay, the
//! browser sender and the DLNA renderer — read its counters, attach a preview
//! channel, and persist the receiver's own name.

use serde::Serialize;
use tauri::ipc::{Channel, Response as IpcResponse};
use tauri::{AppHandle, State};
use tracing::info;

use crate::config;
use crate::receiver::runtime::{
    browser_token, BrowserStatus, DlnaStatus, ReceiverSettings, ReceiverStatus, Receivers,
};
use crate::receiver::stage;
use tauri::Manager;

#[tauri::command]
pub async fn receiver_settings(app: AppHandle) -> Result<ReceiverSettings, String> {
    Ok(config::load_receiver(&app))
}

#[tauri::command]
pub async fn set_receiver_settings(
    app: AppHandle,
    settings: ReceiverSettings,
    receivers: State<'_, Receivers>,
) -> Result<ReceiverSettings, String> {
    let name = settings.name.trim();
    if name.is_empty() {
        return Err("设备名称不能为空".to_string());
    }
    let next = ReceiverSettings {
        name: name.to_string(),
        port: settings.port,
    };
    // A running receiver keeps the name it advertised: senders that already see
    // it must not watch it disappear from their list mid-session.
    if receivers.status().is_some() {
        return Err("接收已开启，先停止再修改名称或端口。".to_string());
    }
    config::save_receiver(&app, &next).map_err(|e| format!("保存接收设置失败：{e}"))?;
    info!("Receiver settings updated: {next:?}");
    Ok(next)
}

#[tauri::command]
pub async fn receiver_start(
    app: AppHandle,
    receivers: State<'_, Receivers>,
    name: Option<String>,
    port: Option<u16>,
) -> Result<ReceiverStatus, String> {
    let saved = config::load_receiver(&app);
    let name = name.unwrap_or(saved.name);
    let port = port.unwrap_or(saved.port);
    let status = receivers.start(&name, port)?;
    info!(
        "AirPlay receiver listening on {}:{} as \"{}\"",
        status.address, status.port, status.name
    );
    Ok(status)
}

#[tauri::command]
pub async fn receiver_stop(receivers: State<'_, Receivers>) -> Result<(), String> {
    receivers.stop()?;
    info!("AirPlay receiver stopped");
    Ok(())
}

#[tauri::command]
pub async fn receiver_status(
    receivers: State<'_, Receivers>,
) -> Result<Option<ReceiverStatus>, String> {
    Ok(receivers.status())
}

/// Attach the live preview. The channel carries one message per H.264 frame; the
/// preview owns the decoder, this side only forwards and counts.
#[tauri::command]
pub async fn receiver_preview(
    receivers: State<'_, Receivers>,
    owner: String,
    channel: Channel<IpcResponse>,
) -> Result<(), String> {
    receivers.attach_preview(owner, channel)
}

#[tauri::command]
pub async fn receiver_preview_stop(
    receivers: State<'_, Receivers>,
    owner: String,
) -> Result<(), String> {
    receivers.detach_preview(&owner);
    Ok(())
}

/// One shape for the page's "how do I reach this receiver" hint.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverEndpoint {
    pub name: String,
    pub address: String,
    pub port: u16,
}

#[tauri::command]
pub async fn receiver_endpoint(
    receivers: State<'_, Receivers>,
) -> Result<Option<ReceiverEndpoint>, String> {
    Ok(receivers.status().map(|status| ReceiverEndpoint {
        name: status.name,
        address: status.address,
        port: status.port,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// The screens the stage can be sent to.
#[tauri::command]
pub async fn receiver_monitors(app: AppHandle) -> Result<Vec<MonitorInfo>, String> {
    let window = app
        .get_webview_window("main")
        .ok_or("主窗口不存在".to_string())?;
    let primary = window
        .primary_monitor()
        .ok()
        .flatten()
        .and_then(|monitor| monitor.name().cloned());
    let monitors = window.available_monitors().map_err(|e| e.to_string())?;
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| {
            let size = monitor.size();
            MonitorInfo {
                index,
                name: monitor
                    .name()
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| format!("显示器 {}", index + 1)),
                width: size.width,
                height: size.height,
                primary: monitor.name().cloned() == primary,
            }
        })
        .collect())
}

#[tauri::command]
pub async fn receiver_stage_open(app: AppHandle, monitor: Option<usize>) -> Result<(), String> {
    stage::open(&app, monitor)
}

#[tauri::command]
pub async fn receiver_stage_close(app: AppHandle) -> Result<(), String> {
    stage::close(&app);
    Ok(())
}

#[tauri::command]
pub async fn receiver_stage_state(app: AppHandle) -> Result<bool, String> {
    Ok(stage::is_open(&app))
}

#[tauri::command]
pub async fn receiver_stage_fullscreen(app: AppHandle, on: bool) -> Result<(), String> {
    stage::set_fullscreen(&app, on)
}

// ------------------------------------------------------------ browser sender

/// The pairing code the extension must present. Read it before opening the
/// receiver so the page can show it without starting anything.
#[tauri::command]
pub async fn browser_code(app: AppHandle) -> Result<String, String> {
    Ok(browser_token(&app))
}

#[tauri::command]
pub async fn browser_start(
    app: AppHandle,
    receivers: State<'_, Receivers>,
) -> Result<BrowserStatus, String> {
    let name = config::load_receiver(&app).name;
    let status = receivers.start_browser(&name, browser_token(&app))?;
    info!("Browser receiver listening on {}", status.address);
    Ok(status)
}

#[tauri::command]
pub async fn browser_stop(receivers: State<'_, Receivers>) -> Result<(), String> {
    receivers.stop_browser()?;
    info!("Browser receiver stopped");
    Ok(())
}

#[tauri::command]
pub async fn browser_status(
    receivers: State<'_, Receivers>,
) -> Result<Option<BrowserStatus>, String> {
    Ok(receivers.browser_status())
}

/// The same frame channel as the AirPlay preview, fed by the browser socket.
#[tauri::command]
pub async fn browser_preview(
    receivers: State<'_, Receivers>,
    owner: String,
    channel: Channel<IpcResponse>,
) -> Result<(), String> {
    receivers.attach_browser_preview(owner, channel)
}

#[tauri::command]
pub async fn browser_preview_stop(
    receivers: State<'_, Receivers>,
    owner: String,
) -> Result<(), String> {
    receivers.detach_browser_preview(&owner);
    Ok(())
}

#[tauri::command]
pub async fn browser_keyframe(receivers: State<'_, Receivers>) -> Result<(), String> {
    receivers.request_browser_keyframe()
}

// ------------------------------------------------------------------- renderer

#[tauri::command]
pub async fn dlna_start(
    app: AppHandle,
    receivers: State<'_, Receivers>,
    monitor: Option<usize>,
) -> Result<DlnaStatus, String> {
    let name = config::load_receiver(&app).name;
    let status = receivers.start_dlna(&name, monitor_rect(&app, monitor))?;
    info!("DLNA renderer announced as {} at {}", status.name, status.location);
    Ok(status)
}

/// Send a running renderer's picture to another screen.
#[tauri::command]
pub async fn dlna_monitor(
    app: AppHandle,
    receivers: State<'_, Receivers>,
    monitor: usize,
) -> Result<(), String> {
    let rect = monitor_rect(&app, Some(monitor)).ok_or_else(|| "没有可用的显示器".to_string())?;
    receivers.dlna_bounds(rect)
}

/// The screen a cast window should cover, in physical pixels — the same
/// ordering `receiver_monitors` reports, so the page's selector and this
/// resolve to the same display.
fn monitor_rect(app: &AppHandle, requested: Option<usize>) -> Option<(i32, i32, i32, i32)> {
    let window = app.get_webview_window("main")?;
    let monitors = window.available_monitors().ok()?;
    if monitors.is_empty() {
        return None;
    }
    let index = match requested {
        Some(index) => index.min(monitors.len() - 1),
        None => {
            let primary = window
                .primary_monitor()
                .ok()
                .flatten()
                .and_then(|monitor| monitor.name().cloned());
            monitors
                .iter()
                .position(|monitor| monitor.name().cloned() == primary)
                .unwrap_or(0)
        }
    };
    let monitor = &monitors[index];
    let position = monitor.position();
    let size = monitor.size();
    Some((
        position.x,
        position.y,
        size.width as i32,
        size.height as i32,
    ))
}

/// Hide the renderer's video window without taking the renderer offline; a new
/// cast (or "放到扩展屏") brings the picture back.
#[tauri::command]
pub async fn dlna_hide(receivers: State<'_, Receivers>) -> Result<(), String> {
    receivers.hide_dlna()
}

#[tauri::command]
pub async fn dlna_stop(receivers: State<'_, Receivers>) -> Result<(), String> {
    receivers.stop_dlna()?;
    info!("DLNA renderer stopped");
    Ok(())
}

#[tauri::command]
pub async fn dlna_status(receivers: State<'_, Receivers>) -> Result<Option<DlnaStatus>, String> {
    Ok(receivers.dlna_status())
}
