//! The device page's one-click fix for a LAN that shows no receivers.
//!
//! Reading the rule store needs no elevation, so the check runs on every page
//! load; writing it is a UAC prompt, so it only happens when the user asks.

use crate::firewall;

#[tauri::command]
pub fn firewall_status() -> bool {
    firewall::is_allowed()
}

/// Blocking on a UAC prompt, so it must not hold a runtime thread.
#[tauri::command]
pub async fn allow_lan_discovery() -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(firewall::allow)
        .await
        .map_err(|error| format!("放行失败：{error}"))??;
    Ok(firewall::is_allowed())
}
