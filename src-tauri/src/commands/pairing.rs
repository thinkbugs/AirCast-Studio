//! Pairing a receiver that asks for a code, as two steps the UI can put a
//! dialog between.
//!
//! The receiver only shows the four-digit code after `/pair-pin-start`, and it
//! accepts the code once, on the connection that asked for it. So the pair is a
//! *session*: [`pair_begin`] opens the connection, starts the receiver showing a
//! code and sends M1, then holds the connection until the user has typed the
//! code and [`pair_submit`] finishes M3..M6. Rebuilding any of that in
//! `pair_submit` would send M1 again, and the receiver — which allows one
//! pairing at a time — would answer `Busy`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use tauri::{AppHandle, State};

use crate::airplay::control::Control;
use crate::airplay::handshake::pairing_headers;
use crate::airplay::pair_setup::PairSetup;
use crate::airplay::pair_store::PairStore;
use crate::airplay::tlv::{self, Tlv8};
use crate::commands::stream::{found_device, pair_store};
use crate::AppState;

/// A pairing waiting for its code, keyed by the device id the UI knows.
struct Pending {
    control: Control,
    setup: PairSetup,
    /// The receiver's M2. `PairSetup` needs it to derive the SRP session, and it
    /// has to be read on the connection that asked for it.
    m2: Vec<u8>,
    name: String,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Ask the receiver to show a code and start the exchange.
#[tauri::command]
pub async fn pair_begin(device_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let device =
        found_device(&device_id, &state).ok_or("设备已不在列表中，请重新扫描后重试")?;
    tauri::async_runtime::spawn_blocking(move || begin(&device))
        .await
        .map_err(|e| format!("配对任务中断：{e}"))?
}

fn begin(device: &crate::airplay::discovery::DiscoveredDevice) -> Result<(), String> {
    let mut control =
        Control::connect(&device.host, device.port).map_err(|e| format!("连接接收端失败：{e:#}"))?;
    let headers = pairing_headers("3");

    // Asking first is what makes most receivers put the digits on screen. A
    // macOS receiver with the AirPlay 2 dialog answers this one with 400 and
    // shows the code only when M1 arrives, so a refusal is a variation on the
    // flow rather than a reason to stop the pairing.
    match control.http("POST", "/pair-pin-start", &headers, &[]) {
        Ok(response) if (200..300).contains(&response.status) => {}
        Ok(response) => {
            tracing::debug!("/pair-pin-start answered {}; asking with M1", response.status)
        }
        Err(error) => tracing::debug!("/pair-pin-start failed: {error:#}; asking with M1"),
    }

    let setup = PairSetup::start();
    let response = control
        .http("POST", "/pair-setup", &headers, &setup.m1())
        .map_err(|e| format!("配对 M1 失败：{e:#}"))?;
    response.ok("配对 M1").map_err(|e| format!("{e:#}"))?;

    // A 200 can still be a refusal: pairing reports its errors in TLV8.
    let m2 = Tlv8::decode(&response.body).map_err(|e| format!("接收端的回复不是 TLV8：{e}"))?;
    if let Some(code) = m2.error() {
        return Err(refusal(&m2, code));
    }
    if m2.sequence() != Some(2) {
        return Err(format!(
            "配对 M1 收到第 {:?} 步，不是第 2 步",
            m2.sequence().unwrap_or(0)
        ));
    }

    PENDING
        .lock()
        .map_err(|_| "配对状态不可用".to_string())?
        .insert(
            device.id.clone(),
            Pending {
                control,
                setup,
                m2: response.body,
                name: display_name(&device.name),
            },
        );
    Ok(())
}

/// Finish with the code the receiver is showing, and keep the identity it hands
/// back.
#[tauri::command]
pub async fn pair_submit(
    device_id: String,
    code: String,
    app: AppHandle,
) -> Result<(), String> {
    let store = pair_store(&app)?;
    tauri::async_runtime::spawn_blocking(move || finish(store, &device_id, &code))
        .await
        .map_err(|e| format!("配对任务中断：{e}"))?
}

fn finish(store: PairStore, device_id: &str, code: &str) -> Result<(), String> {
    let mut pending = PENDING
        .lock()
        .map_err(|_| "配对状态不可用".to_string())?
        .remove(device_id)
        .ok_or("配对会话已过期，请重新开始配对")?;

    let code = code.trim().to_string();
    if code.len() != 4 || !code.chars().all(|digit| digit.is_ascii_digit()) {
        // Put the session back so a typo does not cost the code on the screen.
        PENDING
            .lock()
            .map_err(|_| "配对状态不可用".to_string())?
            .insert(device_id.to_string(), pending);
        return Err("配对码是接收端屏幕上的四位数字".to_string());
    }

    let headers = pairing_headers("3");
    let m3 = pending
        .setup
        .m3(&pending.m2, &code)
        .map_err(|e| format!("{e:#}"))?;
    let response = pending
        .control
        .http("POST", "/pair-setup", &headers, &m3)
        .map_err(|e| format!("配对 M3 失败：{e:#}"))?;
    response.ok("配对 M3").map_err(|e| format!("{e:#}"))?;

    let m5 = pending
        .setup
        .m5(&response.body, &pending.name)
        .map_err(|e| format!("{e:#}"))?;
    let response = pending
        .control
        .http("POST", "/pair-setup", &headers, &m5)
        .map_err(|e| format!("配对 M5 失败：{e:#}"))?;
    response.ok("配对 M5").map_err(|e| format!("{e:#}"))?;

    let mut credentials = pending
        .setup
        .credentials(&response.body)
        .map_err(|e| format!("{e:#}"))?;
    credentials.password = Some(code.clone());
    store
        .put(device_id, &pending.name, &credentials)
        .map_err(|e| format!("保存配对信息失败：{e:#}"))?;
    Ok(())
}

/// The name this device was paired under, if it was.
#[tauri::command]
pub async fn pairing_status(device_id: String, app: AppHandle) -> Result<Option<String>, String> {
    let store = pair_store(&app)?;
    Ok(store
        .stored(&device_id)
        .map_err(|e| format!("{e:#}"))?
        .map(|pairing| pairing.name))
}

/// Drop a pairing that was started but never finished, so the receiver is free
/// for the next attempt.
#[tauri::command]
pub async fn pair_cancel(device_id: String) -> Result<(), String> {
    PENDING
        .lock()
        .map_err(|_| "配对状态不可用".to_string())?
        .remove(&device_id);
    Ok(())
}

#[tauri::command]
pub async fn pair_forget(device_id: String, app: AppHandle) -> Result<(), String> {
    let store = pair_store(&app)?;
    store.forget(&device_id).map_err(|e| format!("{e:#}"))?;
    PENDING
        .lock()
        .map_err(|_| "配对状态不可用".to_string())?
        .remove(&device_id);
    Ok(())
}

/// The receiver's own name, without the mDNS service suffix it advertises
/// under. The name is what the receiver lists us by in its paired-devices view
/// and what the dialog shows for an existing pairing.
fn display_name(service: &str) -> String {
    let trimmed = service
        .trim_end_matches("._airplay._tcp.local.")
        .trim_end_matches("._raop._tcp.local.");
    if trimmed.is_empty() {
        service.to_string()
    } else {
        trimmed.to_string()
    }
}

fn refusal(body: &Tlv8, code: u8) -> String {
    let wait = body
        .value(tlv::BACK_OFF)
        .and_then(|seconds| seconds.first().copied())
        .map(|seconds| format!("，请等待 {seconds} 秒再试"))
        .unwrap_or_default();
    format!("接收端拒绝开始配对：{}{wait}", tlv::error_name(code))
}
