//! The receiving stage window.
//!
//! A cast is something an audience looks at, so it gets its own always-on-top,
//! undecorated window on a monitor of its own choosing — fullscreen there, while
//! the main window stays windowed and usable on the other screen.
//!
//! Same trick as the annotation overlay: borderless fullscreen *on a monitor*
//! (`set_fullscreen_on_monitor` with a point inside it) instead of computing a
//! logical size at an offset, because those two disagree under DPI scaling.

use tauri::{AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tracing::info;

pub const STAGE_LABEL: &str = "receive-stage";

pub fn is_open(app: &AppHandle) -> bool {
    app.get_webview_window(STAGE_LABEL).is_some()
}

/// Open the stage on `monitor` (an index into the monitor list), or on the
/// primary monitor when nobody picked one.
pub fn open(app: &AppHandle, monitor: Option<usize>) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(STAGE_LABEL) {
        cover(&window, monitor)?;
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(app, STAGE_LABEL, WebviewUrl::App("stage.html".into()))
        .title("AirCast Studio 投屏")
        // A real windowed size: leaving fullscreen restores to this instead of
        // the 1×1 the window is born at.
        .inner_size(1280.0, 720.0)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .maximizable(false)
        .minimizable(false)
        .shadow(false)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;

    cover(&window, monitor)?;
    let _ = window.set_always_on_top(true);
    window.show().map_err(|e| e.to_string())?;
    info!(
        "Receive stage opened on monitor {}",
        monitor.map(|index| index.to_string()).unwrap_or_else(|| "auto".to_string())
    );
    Ok(())
}

pub fn close(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(STAGE_LABEL) {
        let _ = window.close();
        info!("Receive stage closed");
    }
}

fn cover(window: &WebviewWindow, requested: Option<usize>) -> Result<(), String> {
    let monitors = window.available_monitors().map_err(|e| e.to_string())?;
    if monitors.is_empty() {
        return window.set_fullscreen(true).map_err(|e| e.to_string());
    }
    let index = match requested {
        Some(index) => index.min(monitors.len() - 1),
        None => default_monitor(window, &monitors),
    };
    let monitor = &monitors[index];
    let position = monitor.position();
    let size = monitor.size();
    let inside = PhysicalPosition::new(
        f64::from(position.x + size.width as i32 / 2),
        f64::from(position.y + size.height as i32 / 2),
    );
    window
        .set_fullscreen_on_monitor(inside)
        .map_err(|e| e.to_string())
}

/// The screen a cast lands on when nobody picked one: the primary monitor.
/// Two screens side by side is the common desk, and the audience looks at the
/// one they can already see — the stage is fullscreen and always-on-top there,
/// so a second screen stays free for the operator.
fn default_monitor(window: &WebviewWindow, monitors: &[tauri::Monitor]) -> usize {
    let primary = window
        .primary_monitor()
        .ok()
        .flatten()
        .map(|monitor| monitor.name().cloned())
        .unwrap_or(None);
    monitors
        .iter()
        .position(|monitor| monitor.name().cloned() == primary)
        .unwrap_or(0)
}

/// Enter or leave fullscreen on the stage, the way the meeting hub does it:
/// remember the windowed frame, lift the window into the topmost band while it
/// owns the whole screen (a taskbar that will not yield otherwise sits on top),
/// and put both back on the way out. tao only un-hides a window when fullscreen
/// ends, it does not re-apply the pre-fullscreen rect, so the frame is ours to
/// restore.
pub fn set_fullscreen(app: &AppHandle, on: bool) -> Result<(), String> {
    let window = app
        .get_webview_window(STAGE_LABEL)
        .ok_or_else(|| "投屏窗口未打开".to_string())?;
    if on {
        remember_frame(&window);
        window.set_fullscreen(true).map_err(|e| e.to_string())?;
        let _ = window.set_always_on_top(true);
    } else {
        let _ = window.set_always_on_top(false);
        window.set_fullscreen(false).map_err(|e| e.to_string())?;
        restore_frame(&window);
    }
    Ok(())
}

struct SavedFrame {
    maximized: bool,
    position: tauri::PhysicalPosition<i32>,
    size: tauri::PhysicalSize<u32>,
}

static SAVED_FRAME: std::sync::Mutex<Option<SavedFrame>> = std::sync::Mutex::new(None);

/// Client size, not the outer rect: restoring the outer one grows the frame by
/// the border on every round trip.
fn remember_frame(window: &WebviewWindow) {
    let frame = match (window.is_maximized(), window.outer_position(), window.inner_size()) {
        (Ok(maximized), Ok(position), Ok(size)) => Some(SavedFrame {
            maximized,
            position,
            size,
        }),
        _ => None,
    };
    if let Ok(mut slot) = SAVED_FRAME.lock() {
        *slot = frame;
    }
}

fn restore_frame(window: &WebviewWindow) {
    let frame = SAVED_FRAME.lock().ok().and_then(|mut slot| slot.take());
    let Some(frame) = frame else { return };
    if frame.maximized {
        // SW_RESTORE then SW_MAXIMIZE: maximising an already-maximised window is
        // a no-op, so the stale rect would survive.
        let _ = window.unmaximize();
        let _ = window.maximize();
    } else {
        let _ = window.set_size(frame.size);
        let _ = window.set_position(frame.position);
    }
}
