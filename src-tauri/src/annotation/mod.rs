//! The annotation overlay.
//!
//! A second window: transparent, undecorated, always on top, covering the
//! monitor we mirror. It is deliberately not composited into the stream by us —
//! the screen duplicator already grabs whatever is on top of the desktop, so ink
//! drawn here leaves through the same path as any other window and shows up on
//! the receiver without a second encoder or a second protocol.
//!
//! Which monitor that is comes from the running session: casting an extended
//! screen has to put the ink on *that* screen, or the audience sees nothing while
//! the presenter draws on their own private display.
//!
//! The one thing only the desktop layer can do is hand input back to the
//! applications underneath: `set_ignore_cursor_events` makes the whole window
//! click-through, which is what "lock" means in the toolbar.

use crate::stream::mirror::CaptureTarget;
use tauri::{AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tracing::info;

pub const OVERLAY_LABEL: &str = "annotate";

/// Whether the overlay window exists right now.
pub fn is_open(app: &AppHandle) -> bool {
    app.get_webview_window(OVERLAY_LABEL).is_some()
}

/// Create the overlay, or show the one already there.
///
/// `target` is the monitor the cast is reading. Borderless fullscreen *on that
/// monitor* is used rather than a logical-pixel size at an offset: the capture
/// path works in physical pixels, and on a display at 150 % scaling the two
/// disagree, which would put the ink beside the cursor instead of on it.
pub fn open(app: &AppHandle, target: Option<&CaptureTarget>) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(OVERLAY_LABEL) {
        cover(&window, target)?;
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(
        app,
        OVERLAY_LABEL,
        WebviewUrl::App("annotate.html".into()),
    )
    .title("AirCast Studio 批注")
    .inner_size(1.0, 1.0)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .closable(false)
    .shadow(false)
    .visible(true)
    .build()
    .map_err(|e| e.to_string())?;

    cover(&window, target)?;
    info!(
        "Annotation overlay opened on {}",
        target.map(|t| t.monitor.as_str()).unwrap_or("the primary display")
    );
    Ok(())
}

fn cover(window: &WebviewWindow, target: Option<&CaptureTarget>) -> Result<(), String> {
    match target {
        Some(target) => {
            // Any point inside the monitor identifies it; the centre avoids
            // landing on a shared edge with its neighbour.
            let inside = PhysicalPosition::new(
                f64::from(target.x + target.width as i32 / 2),
                f64::from(target.y + target.height as i32 / 2),
            );
            window
                .set_fullscreen_on_monitor(inside)
                .map_err(|e| e.to_string())
        }
        None => window.set_fullscreen(true).map_err(|e| e.to_string()),
    }
}

/// Destroy the overlay. Ink is not kept: an annotation is a live gesture, and a
/// half-finished drawing should not reappear over next week's deck.
pub fn close(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(OVERLAY_LABEL) {
        let _ = window.close();
        info!("Annotation overlay closed");
    }
}

/// Hand the mouse back to whatever is underneath the ink.
pub fn set_passthrough(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let window = app
        .get_webview_window(OVERLAY_LABEL)
        .ok_or_else(|| "批注层尚未打开".to_string())?;
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|e| e.to_string())
}
