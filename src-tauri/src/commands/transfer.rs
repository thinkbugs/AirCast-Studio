//! Commands behind the transfer page: start/stop the LAN transfer server, hand
//! out its QR code, and manage where incoming files land.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tracing::info;

use crate::transfer::discovery::{FileDiscovery, Peer};
use crate::transfer::server::{self, SnapdropConfig};
use crate::transfer::{ReceivedFile, Transfer};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferStatus {
    pub running: bool,
    pub url: Option<String>,
    pub qr: Option<String>,
    pub device_name: String,
    pub storage_dir: String,
    pub port: u16,
    /// Other AirCast Studio instances that can receive a file right now.
    pub peers: Vec<Peer>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferSnapshot {
    pub status: TransferStatus,
    pub received: Vec<ReceivedFile>,
}

async fn snapshot(transfer: &Transfer, config_path: &std::path::Path) -> TransferSnapshot {
    let config = match transfer.store() {
        Some(store) => store.read().await.clone(),
        None => server::load_config_from(config_path),
    };
    let url = transfer.url();
    let qr = url.as_deref().and_then(|url| server::generate_qr_code(url).ok());
    TransferSnapshot {
        status: TransferStatus {
            running: transfer.is_running(),
            url,
            qr,
            device_name: config.device_name,
            storage_dir: config.storage_dir,
            port: config.port,
            peers: transfer.peers(),
        },
        received: transfer.recent(),
    }
}

/// The static web app the phone opens. In a packaged build it is a bundle
/// resource; during development it is read from the source tree.
fn assets_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join("assets").join("snapdrop"));
        candidates.push(dir.join("snapdrop"));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("snapdrop"),
    );
    for candidate in candidates {
        if candidate.join("index.html").exists() {
            return Ok(candidate);
        }
    }
    Err("找不到文件传送页面资源（assets/snapdrop）".to_string())
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|error| format!("没有配置目录：{error}"))?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir.join("transfer.json"))
}

#[tauri::command]
pub async fn transfer_start(
    app: AppHandle,
    transfer: State<'_, Transfer>,
    port: Option<u16>,
) -> Result<TransferSnapshot, String> {
    let path = config_path(&app)?;
    if transfer.is_running() {
        return Ok(snapshot(&transfer, &path).await);
    }
    let assets = assets_dir(&app)?;
    let port = port.unwrap_or_else(|| server::load_config_from(&path).port);
    let started = server::start_snapdrop_server(port, assets, app.clone(), path.clone(), None).await?;
    info!("File transfer ready at {}", started.url);
    let bound = started
        .url
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(port);
    let name = server::load_config_from(&path).device_name;
    let instance = uuid::Uuid::new_v4().to_string();
    match FileDiscovery::start(&instance, &name, bound) {
        Ok(discovery) => transfer.set_discovery(discovery),
        // The page still works without peer discovery; say so instead of failing.
        Err(error) => info!("Peer discovery unavailable: {error}"),
    }
    transfer.set_started(started);
    Ok(snapshot(&transfer, &path).await)
}

#[tauri::command]
pub async fn transfer_stop(
    app: AppHandle,
    transfer: State<'_, Transfer>,
) -> Result<TransferSnapshot, String> {
    let path = config_path(&app)?;
    if let Some(started) = transfer.take() {
        started.stop();
        info!("File transfer stopped");
    }
    Ok(snapshot(&transfer, &path).await)
}

#[tauri::command]
pub async fn transfer_status(
    app: AppHandle,
    transfer: State<'_, Transfer>,
) -> Result<TransferSnapshot, String> {
    let path = config_path(&app)?;
    Ok(snapshot(&transfer, &path).await)
}

#[tauri::command]
pub async fn transfer_set_config(
    app: AppHandle,
    transfer: State<'_, Transfer>,
    device_name: String,
    storage_dir: String,
    port: u16,
) -> Result<TransferSnapshot, String> {
    let name = device_name.trim();
    if name.is_empty() {
        return Err("设备名称不能为空".to_string());
    }
    if storage_dir.trim().is_empty() {
        return Err("保存目录不能为空".to_string());
    }
    if transfer.is_running() {
        return Err("传送已开启，先停止再修改设置。".to_string());
    }
    let next = SnapdropConfig {
        device_name: name.to_string(),
        storage_dir: storage_dir.trim().to_string(),
        lan_ip: server::lan_ip(),
        port,
    };
    let path = config_path(&app)?;
    server::write_config(&path, &next)?;
    Ok(snapshot(&transfer, &path).await)
}

#[tauri::command]
pub async fn transfer_pick_dir(app: AppHandle) -> Result<Option<String>, String> {
    let start = app
        .path()
        .download_dir()
        .map(|dir| dir.join("AirCast Studio"))
        .ok();
    let picked = tokio::task::spawn_blocking(move || {
        let mut dialog = rfd::FileDialog::new().set_title("选择接收文件的保存目录");
        if let Some(dir) = start.as_ref().filter(|dir| dir.exists()) {
            dialog = dialog.set_directory(dir);
        }
        dialog.pick_folder()
    })
    .await
    .map_err(|error| error.to_string())?;
    Ok(picked.map(|path| path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn transfer_open_dir(path: String) -> Result<(), String> {
    let dir = PathBuf::from(&path);
    if !dir.exists() {
        std::fs::create_dir_all(&dir).map_err(|error| format!("无法创建目录：{error}"))?;
    }
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new("explorer");
        command.arg(&dir);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(&dir);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(&dir);
        command
    };
    command
        .spawn()
        .map_err(|error| format!("无法打开目录：{error}"))?;
    Ok(())
}

#[tauri::command]
pub async fn transfer_peers(transfer: State<'_, Transfer>) -> Result<Vec<Peer>, String> {
    Ok(transfer.peers())
}

/// Send one file to another AirCast Studio instance. The receiving side writes
/// it through the same /upload door the web page uses, so both paths land in
/// the same folder and report the same event.
#[tauri::command]
pub async fn transfer_send(
    transfer: State<'_, Transfer>,
    peer_id: String,
    path: String,
) -> Result<String, String> {
    let peer = transfer
        .peers()
        .into_iter()
        .find(|peer| peer.id == peer_id)
        .ok_or("这台设备已经不在列表里了")?;
    let file = PathBuf::from(&path);
    if !file.is_file() {
        return Err("请选择一个文件".to_string());
    }
    let reply = crate::transfer::client::send_file(&peer.host, peer.port, &file).await?;
    info!(
        "Sent {} to {}:{}",
        file.display(),
        peer.host,
        peer.port
    );
    Ok(reply)
}

#[tauri::command]
pub async fn transfer_pick_file() -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("选择要发送的文件")
            .pick_file()
    })
    .await
    .map_err(|error| error.to_string())?;
    Ok(picked.map(|path| path.to_string_lossy().to_string()))
}
