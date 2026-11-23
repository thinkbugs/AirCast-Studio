//! Tauri commands for the extended-screen (virtual display) setup.
//!
//! Every operation is customer-initiated: the frontend shows what will happen
//! and calls these only after confirmation. No command installs anything in the
//! background.

use crate::AppState;
use crate::capture::monitors::DisplayMode;
use crate::virtual_display::{self, VirtualDisplayStatus};
use std::sync::atomic::Ordering;
use tauri::State;

fn describe(error: anyhow::Error) -> String {
    format!("{error:#}")
}

#[tauri::command]
pub async fn virtual_display_status() -> Result<VirtualDisplayStatus, String> {
    virtual_display::status().await.map_err(describe)
}

#[tauri::command]
pub async fn virtual_display_install(
    package: Option<String>,
) -> Result<VirtualDisplayStatus, String> {
    let package = package
        .filter(|path| !path.trim().is_empty())
        .map(std::path::PathBuf::from);
    virtual_display::install(package).await.map_err(describe)
}

#[tauri::command]
pub async fn virtual_display_set_enabled(enabled: bool) -> Result<VirtualDisplayStatus, String> {
    let result = if enabled {
        virtual_display::enable().await
    } else {
        virtual_display::disable().await
    };
    result.map_err(describe)
}

#[tauri::command]
pub async fn virtual_display_uninstall() -> Result<VirtualDisplayStatus, String> {
    virtual_display::uninstall().await.map_err(describe)
}

/// Native picker for an offline driver package. Cancel is `None`, not an error.
#[tauri::command]
pub async fn pick_virtual_display_package() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("选择扩展屏驱动包（.zip）")
            .add_filter("驱动包", &["zip"])
            .pick_file()
            .map(|path| path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())
}

/// Resolutions the extended screen itself advertises.
#[tauri::command]
pub async fn virtual_display_modes() -> Result<Vec<DisplayMode>, String> {
    tauri::async_runtime::spawn_blocking(virtual_display::modes)
        .await
        .map_err(|e| e.to_string())?
        .map_err(describe)
}

/// Resize the extended screen. Refused while a cast is running: the encoder, the
/// annotation canvas and the receiver all fixed the geometry when the session
/// opened, and changing it underneath them produces a torn or mis-scaled picture.
#[tauri::command]
pub async fn virtual_display_set_resolution(
    width: u32,
    height: u32,
    state: State<'_, AppState>,
) -> Result<VirtualDisplayStatus, String> {
    if state.mirror.running_flag().load(Ordering::SeqCst) {
        return Err("投屏进行中，先停止再改扩展屏分辨率。".to_string());
    }
    if width == 0 || height == 0 || width > 7680 || height > 4320 {
        return Err("这个分辨率超出可设置的范围。".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || virtual_display::set_resolution(width, height))
        .await
        .map_err(|e| e.to_string())?
        .map_err(describe)?;
    virtual_display::status().await.map_err(describe)
}
