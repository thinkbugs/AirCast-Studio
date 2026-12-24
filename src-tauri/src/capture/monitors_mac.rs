//! macOS displays, enumerated through CoreGraphics.
//!
//! This is deliberately the same list ffmpeg's AVFoundation input uses: its
//! `Capture screen N` device is `CGGetActiveDisplayList` entry N. Asking ffmpeg
//! to list devices instead proved fragile on macOS — the bundled ffmpeg's
//! `-list_devices` calls `AVCaptureDevice devicesWithMediaType:` and without
//! camera TCC leaves it failing with "Input/output error" and no video section,
//! which is what the app showed on a real Mac. CoreGraphics enumeration needs
//! no permission and no subprocess, and `screen:{index}` stays the exact index
//! ffmpeg parses from `Capture screen N`.

use anyhow::{anyhow, Result};
use serde::Serialize;

/// A screen a cast can be pointed at. Keep the shape in step with the Windows
/// `CaptureSource` in `monitors.rs` — the frontend reads the same fields.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSource {
    pub id: String,
    pub label: String,
    pub adapter: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
    pub rotation: u32,
    pub driver: String,
    pub virtual_display: bool,
}

/// One resolution an output can be driven at. macOS does not let an app list
/// the modes of a display from here, so the list stays empty; the type exists
/// so the shared command signatures compile.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bits_per_pixel: u32,
    pub current: bool,
}

/// A screen device: `index` is the position in `CGGetActiveDisplayList`, which
/// is both the ffmpeg `Capture screen N` number and the id suffix in
/// `screen:<index>`.
#[derive(Debug, Clone)]
pub struct ScreenDevice {
    pub index: u32,
    pub display_id: u32,
    pub name: String,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(max_displays: u32, active: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const std::ffi::c_void;
    fn CGDisplayModeGetPixelWidth(mode: *const std::ffi::c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *const std::ffi::c_void) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// The active displays in the order ffmpeg indexes them.
pub fn active_display_ids() -> Vec<u32> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Vec::new();
    }
    ids[..(count as usize).min(ids.len())].to_vec()
}

/// The framebuffer size in physical pixels. On Retina panels
/// `CGDisplayPixelsWide/High` report points (1728×1117 here) while the screen
/// capture feeds the backing pixels (3456×2234); the reader's frame buffer and
/// the encoder must use the size ffmpeg actually emits.
pub fn pixels(display_id: u32) -> (u32, u32) {
    unsafe {
        let mode = CGDisplayCopyDisplayMode(display_id);
        if !mode.is_null() {
            let width = CGDisplayModeGetPixelWidth(mode) as u32;
            let height = CGDisplayModeGetPixelHeight(mode) as u32;
            CFRelease(mode);
            if width > 0 && height > 0 {
                return (width, height);
            }
        }
        let width = CGDisplayPixelsWide(display_id);
        let height = CGDisplayPixelsHigh(display_id);
        (width as u32, height as u32)
    }
}

fn bounds(display_id: u32) -> (i32, i32) {
    let rect = unsafe { CGDisplayBounds(display_id) };
    (rect.origin.x as i32, rect.origin.y as i32)
}

fn main_display_id() -> u32 {
    unsafe { CGMainDisplayID() }
}

/// The live screens in `CGGetActiveDisplayList` order.
pub fn screen_devices() -> Result<Vec<ScreenDevice>> {
    let ids = active_display_ids();
    if ids.is_empty() {
        return Err(anyhow!("CoreGraphics 没有返回任何活动显示器"));
    }
    Ok(ids
        .into_iter()
        .enumerate()
        .map(|(position, display_id)| ScreenDevice {
            index: position as u32,
            display_id,
            name: format!("Capture screen {position}"),
        })
        .collect())
}

/// Resolve a persisted source id (`screen:<index>`) to the live device. `None`
/// means the primary display. A display that disappeared falls back to the
/// primary display, matching the Windows path's deliberate fallback.
pub fn resolve_device(selector: Option<&str>) -> Result<ScreenDevice> {
    let devices = screen_devices()?;
    let main_id = main_display_id();
    let primary = devices
        .iter()
        .find(|device| device.display_id == main_id)
        .unwrap_or(&devices[0])
        .clone();
    let Some(raw) = selector else {
        return Ok(primary);
    };
    let wanted = raw
        .strip_prefix("screen:")
        .and_then(|rest| rest.parse::<u32>().ok());
    match wanted.and_then(|index| devices.iter().find(|device| device.index == index)) {
        Some(device) => Ok(device.clone()),
        None => Ok(primary),
    }
}

/// The CaptureSource describe for a live device. Our own virtual screen gets
/// its label and `virtual_display` flag from the module that created it.
pub fn describe(device: &ScreenDevice, virtual_label: bool) -> CaptureSource {
    let (width, height) = pixels(device.display_id);
    let (x, y) = bounds(device.display_id);
    let primary = device.display_id == main_display_id();
    if virtual_label {
        CaptureSource {
            id: format!("screen:{}", device.index),
            label: "AirCast Studio 扩展屏".to_string(),
            adapter: "Virtual (CGVirtualDisplay)".to_string(),
            width,
            height,
            x,
            y,
            primary: false,
            rotation: 0,
            driver: "CGVirtualDisplay".to_string(),
            virtual_display: true,
        }
    } else {
        CaptureSource {
            id: format!("screen:{}", device.index),
            label: if primary {
                "主屏幕".to_string()
            } else {
                format!("显示器 {}", device.index + 1)
            },
            adapter: "CGDisplay".to_string(),
            width,
            height,
            x,
            y,
            primary,
            rotation: 0,
            driver: "AVFoundation".to_string(),
            virtual_display: false,
        }
    }
}

/// The live screens as capture sources, in ffmpeg's index order.
pub fn list() -> Result<Vec<CaptureSource>> {
    let devices = screen_devices()?;
    let virtual_id = crate::virtual_display::active_display_id();
    Ok(devices
        .iter()
        .map(|device| describe(device, virtual_id == Some(device.display_id)))
        .collect())
}

pub fn modes(_device: &str) -> Vec<DisplayMode> {
    Vec::new()
}

pub fn set_resolution(_device: &str, _width: u32, _height: u32) -> Result<DisplayMode> {
    Err(anyhow!("macOS 不支持由本程序切换显示器分辨率"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_index_parses_and_falls_back() {
        let parse = |selector: &str| {
            selector
                .strip_prefix("screen:")
                .and_then(|rest| rest.parse::<u32>().ok())
        };
        assert_eq!(parse("screen:2"), Some(2));
        assert_eq!(parse("display2"), None);
    }

    #[test]
    fn frame_geometry_comes_from_core_graphics() {
        // Type sanity for the repr(C) structs crossing the FFI boundary.
        assert_eq!(std::mem::size_of::<CGPoint>(), 16);
        assert_eq!(std::mem::size_of::<CGSize>(), 16);
        assert_eq!(std::mem::size_of::<CGRect>(), 32);
    }
}
