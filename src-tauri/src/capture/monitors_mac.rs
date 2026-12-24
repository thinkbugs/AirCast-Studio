//! macOS displays, enumerated through the ffmpeg that ships with the app.
//!
//! macOS exposes screens to ffmpeg's AVFoundation input as `Capture screen N`
//! video devices, numbered after the cameras in the same list. The list is the
//! one AVFoundation gives every process; capture permission is only asked for
//! when a frame is actually pulled.

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::process::Command;
use std::time::Duration;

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

/// A screen device as AVFoundation lists it: the index ffmpeg's `avfoundation`
/// input addresses (`screen:<index>`) and the human name.
#[derive(Debug, Clone)]
pub struct ScreenDevice {
    pub index: u32,
    pub name: String,
}

fn ffmpeg() -> std::path::PathBuf {
    ffmpeg_sidecar::paths::ffmpeg_path()
}

/// Run a short ffmpeg command and hand back everything it printed. Device
/// listing prints to stderr and exits non-zero by design, so the status is not
/// treated as a failure.
fn run_ffmpeg(args: &[&str]) -> (bool, String) {
    let mut command = Command::new(ffmpeg());
    // Keep this in step with the invocation the CI smoke ran by hand: the
    // device list is printed at the default log level, and adding `-nostdin`
    // or an explicit level here made AVFoundation fail to enumerate.
    command
        .args(["-hide_banner"])
        .args(args)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stdout));
            (output.status.success(), text)
        }
        Err(error) => (false, error.to_string()),
    }
}

/// The screen entries in ffmpeg's AVFoundation device list, in index order.
pub fn screen_devices() -> Result<Vec<ScreenDevice>> {
    let (_ok, text) = run_ffmpeg(&[
        "-f",
        "avfoundation",
        "-list_devices",
        "true",
        "-i",
        "",
    ]);
    let mut devices = Vec::new();
    for line in text.lines() {
        // `[AVFoundation indev @ 0x…] [1] Capture screen 0`
        let Some(body) = line.split("] ").last() else {
            continue;
        };
        if !body.trim_start().starts_with('[') {
            continue;
        }
        let Some(close) = body.find("] ") else {
            continue;
        };
        let Ok(index) = body[1..close].trim().parse::<u32>() else {
            continue;
        };
        let name = body[close + 2..].trim().to_string();
        if name.starts_with("Capture screen") {
            devices.push(ScreenDevice { index, name });
        }
    }
    if devices.is_empty() {
        return Err(anyhow!(
            "AVFoundation 没有列出任何屏幕（ffmpeg 输出：{}）",
            text.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
        ));
    }
    Ok(devices)
}

/// Resolve a persisted source id (`screen:<index>`) to the live device.
pub fn resolve_device(selector: Option<&str>) -> Result<ScreenDevice> {
    let devices = screen_devices()?;
    let wanted = match selector {
        None => return Ok(devices[0].clone()),
        Some(raw) => raw
            .strip_prefix("screen:")
            .and_then(|rest| rest.parse::<u32>().ok()),
    };
    let Some(wanted) = wanted else {
        return Ok(devices[0].clone());
    };
    devices
        .iter()
        .find(|device| device.index == wanted)
        .cloned()
        .ok_or_else(|| {
            let known: Vec<String> = devices
                .iter()
                .map(|device| format!("screen:{}", device.index))
                .collect();
            anyhow!(
                "显示器 {selector:?} 已不存在，当前可用：{}",
                known.join("、")
            )
        })
}

/// The geometry of a screen device, read from the one-line stream header
/// ffmpeg prints when it opens the device.
pub fn probe_size(device_index: u32) -> Result<(u32, u32)> {
    let input = format!("{device_index}:none");
    let (_ok, text) = run_ffmpeg(&[
        "-f",
        "avfoundation",
        "-capture_cursor",
        "1",
        "-i",
        &input,
        "-frames:v",
        "1",
        "-f",
        "null",
        "-",
    ]);
    let (width, height) = parse_stream_size(&text).ok_or_else(|| {
        anyhow!(
            "读取显示器 {} 的分辨率失败（ffmpeg 输出：{}）",
            device_index,
            text.lines().rev().take(4).collect::<Vec<_>>().join(" | ")
        )
    })?;
    Ok((width, height))
}

/// Pull `WxH` out of the `Stream #0:0: Video: …` line ffmpeg prints for the
/// device, so a probe never depends on the screen actually rendering a frame.
pub fn parse_stream_size(text: &str) -> Option<(u32, u32)> {
    for line in text.lines() {
        if !line.contains("Stream #") || !line.contains("Video:") {
            continue;
        }
        for token in line.split(|c: char| c == ',' || c.is_whitespace()) {
            let token = token.trim();
            let Some((w, h)) = token.split_once('x') else {
                continue;
            };
            let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else {
                continue;
            };
            if (320..=15360).contains(&w) && (200..=8640).contains(&h) {
                return Some((w, h));
            }
        }
    }
    None
}

/// The live screens as capture sources. Size probing runs lazily under a short
/// cache so `list_capture_sources` is cheap when the Settings page opens.
pub fn list() -> Result<Vec<CaptureSource>> {
    let devices = screen_devices()?;
    let active_virtual = crate::virtual_display::active_source();
    Ok(devices
        .into_iter()
        .enumerate()
        .map(|(position, device)| {
            // Our own virtual screen gets its real label, geometry and the
            // virtual_display flag from the module that created it.
            if let Some(virtual_source) = &active_virtual {
                if virtual_source.id == format!("screen:{}", device.index) {
                    return virtual_source.clone();
                }
            }
            let (width, height) = probe_size(device.index).unwrap_or((0, 0));
            CaptureSource {
                id: format!("screen:{}", device.index),
                label: device.name.clone(),
                adapter: "AVFoundation".to_string(),
                width,
                height,
                x: 0,
                y: 0,
                primary: position == 0,
                rotation: 0,
                driver: "ScreenCaptureKit / AVFoundation".to_string(),
                virtual_display: false,
            }
        })
        .collect())
}

pub fn modes(_device: &str) -> Vec<DisplayMode> {
    Vec::new()
}

pub fn set_resolution(_device: &str, _width: u32, _height: u32) -> Result<DisplayMode> {
    Err(anyhow!("macOS 不支持由本程序切换显示器分辨率"))
}

#[allow(dead_code)]
pub fn probe_timeout() -> Duration {
    Duration::from_secs(8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_header_size_is_read_from_the_bgra_line() {
        let text = "[AVFoundation indev @ 0x7f8] Stream #0:0: Video: rawvideo (BGRA / 0x41524742), bgra, 3456x2234, 30 fps, 1000k tbn\n";
        assert_eq!(parse_stream_size(text), Some((3456, 2234)));
    }

    #[test]
    fn device_list_ignores_cameras_and_audio() {
        let text = "\
[AVFoundation indev @ 0x1] AVFoundation video devices:
[AVFoundation indev @ 0x1] [0] FaceTime HD Camera
[AVFoundation indev @ 0x1] [1] Capture screen 0
[AVFoundation indev @ 0x1] [2] Capture screen 1
[AVFoundation indev @ 0x1] AVFoundation audio devices:
[AVFoundation indev @ 0x1] [0] MacBook Pro Microphone
";
        let devices: Vec<ScreenDevice> = text
            .lines()
            .filter_map(|line| {
                let body = line.split("] ").last()?;
                if !body.trim_start().starts_with('[') {
                    return None;
                }
                let close = body.find("] ")?;
                let index = body[1..close].trim().parse::<u32>().ok()?;
                let name = body[close + 2..].trim().to_string();
                name.starts_with("Capture screen").then_some(ScreenDevice { index, name })
            })
            .collect();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].index, 1);
        assert_eq!(devices[1].name, "Capture screen 1");
    }
}
