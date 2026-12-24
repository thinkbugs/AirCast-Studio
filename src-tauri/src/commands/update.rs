//! Commands behind the update section of the 关于 page.
//!
//! The check result is cached so 「下载更新」 installs the very version the user
//! was shown, and so a download does not ask GitHub twice in a row.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tauri::ipc::Channel;
use tauri::AppHandle;
use tracing::info;

use crate::update::{self, Installer, Progress, UpdateInfo};

/// What the last check saw, or `None` before the first one.
static LAST: OnceLock<Mutex<Option<UpdateInfo>>> = OnceLock::new();

fn remembered() -> Option<UpdateInfo> {
    LAST.get()?.lock().ok().and_then(|slot| slot.clone())
}

/// The version this build reports, so the page never carries a hard-coded number.
#[tauri::command]
pub async fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<UpdateInfo, String> {
    let current = app.package_info().version.to_string();
    let info = tauri::async_runtime::spawn_blocking(move || update::check(&current))
        .await
        .map_err(|e| e.to_string())??;
    info!(
        "Update check: running v{}, latest v{} ({})",
        info.current,
        info.latest,
        if info.has_update { "update available" } else { "up to date" }
    );
    LAST.get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|e| e.to_string())?
        .clone_from(&Some(info.clone()));
    Ok(info)
}

/// Download the installer the last check advertised, reporting each chunk.
#[tauri::command]
pub async fn download_update(channel: Channel<Progress>) -> Result<String, String> {
    let installer = remembered()
        .and_then(|info| info.installer)
        .ok_or("请先检查更新，再下载安装包。")?;
    let path = tauri::async_runtime::spawn_blocking(move || download(&installer, channel))
        .await
        .map_err(|e| e.to_string())??;
    Ok(path.display().to_string())
}

fn download(installer: &Installer, channel: Channel<Progress>) -> Result<PathBuf, String> {
    info!("Downloading the {} installer ({} bytes)", installer.name, installer.size);
    update::download(installer, |progress| {
        let _ = channel.send(progress);
    })
}

/// Run the downloaded installer and quit, which is the only way the files it
/// replaces are not held open by us.
#[tauri::command]
pub async fn install_update(app: AppHandle, path: String) -> Result<(), String> {
    let file = Path::new(&path);
    let expected = std::env::temp_dir().join("AirCast Studio");
    if file.parent() != Some(expected.as_path()) {
        return Err("只能运行由本程序下载的安装包。".to_string());
    }
    if !file.is_file() {
        return Err("安装包不在下载目录里，请重新下载。".to_string());
    }
    update::install(file)?;
    info!("Installer launched from {path}; closing AirCast Studio");
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub async fn open_releases() -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new("explorer");
        command.arg(update::RELEASES_PAGE);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(update::RELEASES_PAGE);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(update::RELEASES_PAGE);
        command
    };
    command
        .spawn()
        .map_err(|e| format!("无法打开浏览器：{e}"))?;
    Ok(())
}
