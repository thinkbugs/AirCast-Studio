//! macOS screen capture, fed by the ffmpeg the app already ships.
//!
//! ffmpeg's AVFoundation input has a screen device (`Capture screen N`) that
//! delivers the same BGRA frames the Windows Desktop Duplication path hands the
//! encoder, so the rest of the pipeline — encoder pump, access-unit grouper,
//! mirror writer — does not need a macOS branch. A reader thread drains ffmpeg's
//! stdout into a latest-frame slot: the pump polls at its own cadence and a
//! frame it does not pick up is simply replaced, the same "newest desktop only"
//! behaviour DXGI AcquireNextFrame gives us.
//!
//! macOS asks for Screen Recording permission the first time a frame is pulled;
//! the process that must hold it is the app (AVFoundation attributes the request
//! to the responsible application), so a denied grant surfaces here as ffmpeg
//! exiting with no frames rather than as a black cast.

use anyhow::{anyhow, Context, Result};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::{info, warn};

use super::liveness::{self, Liveness};
use super::monitors::{self, CaptureSource};

const CAPTURE_FPS: u32 = 30;

struct Latest {
    seq: u64,
    pixels: Vec<u8>,
    failure: Option<String>,
    closed: bool,
}

pub struct ScreenCapture {
    source: CaptureSource,
    width: u32,
    height: u32,
    shared: Arc<(Mutex<Latest>, Condvar)>,
    child: Arc<Mutex<Option<Child>>>,
    reader: Option<JoinHandle<()>>,
    seen: u64,
}

impl ScreenCapture {
    pub fn new() -> Result<Self> {
        Self::for_source(None)
    }

    pub fn for_source(selector: Option<&str>) -> Result<Self> {
        let device = monitors::resolve_device(selector)?;
        let (width, height) = monitors::pixels(device.display_id);
        if width == 0 || height == 0 {
            return Err(anyhow!(
                "显示器 {}（displayID={}）没有有效分辨率",
                device.index,
                device.display_id
            ));
        }
        let frame_bytes = width as usize * height as usize * 4;
        // The string form takes ffmpeg's "Capture screen N" branch, which maps
        // N straight onto CGGetActiveDisplayList[N] without enumerating cameras
        // — the numeric form depends on how many cameras AVFoundation happened
        // to list, which is exactly what TCC can hide.
        let input = format!("Capture screen {}:none", device.index);
        let args = [
            "-hide_banner".to_string(),
            "-nostdin".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
            "-f".to_string(),
            "avfoundation".to_string(),
            // The screen input does not offer yuv420p (ffmpeg's default, which
            // makes it fail with "Selected pixel format is not supported");
            // its list is uyvy422/yuyv422/nv12/0rgb/bgr0. bgr0 converts to the
            // bgra rawvideo output with no colour matrix in the path.
            "-pixel_format".to_string(),
            "bgr0".to_string(),
            "-capture_cursor".to_string(),
            "1".to_string(),
            "-framerate".to_string(),
            CAPTURE_FPS.to_string(),
            "-i".to_string(),
            input,
            // AVFoundation screen frames carry no usable constant rate for
            // ffmpeg's default vsync: the output muxer repeats the first frame
            // for every later one, so the cast shows one frozen picture while
            // the input itself is changing (`showinfo` checksums differ).
            "-fps_mode".to_string(),
            "passthrough".to_string(),
            "-an".to_string(),
            "-f".to_string(),
            "rawvideo".to_string(),
            "-pix_fmt".to_string(),
            "bgra".to_string(),
            "-".to_string(),
        ];
        let ffmpeg = ffmpeg_sidecar::paths::ffmpeg_path();
        info!(
            "Starting macOS capture: {} ({width}x{height}) via {}",
            device.name,
            ffmpeg.display()
        );
        let mut child = Command::new(&ffmpeg)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("Failed to spawn {}", ffmpeg.display()))?;
        let mut stdout = child.stdout.take().context("ffmpeg stdout missing")?;
        let mut stderr = child.stderr.take().context("ffmpeg stderr missing")?;

        let shared: Arc<(Mutex<Latest>, Condvar)> = Arc::new((
            Mutex::new(Latest {
                seq: 0,
                pixels: Vec::new(),
                failure: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let thread_shared = Arc::clone(&shared);
        let reader = std::thread::Builder::new()
            .name("mac-capture-reader".into())
            .spawn(move || {
                let mut frame = vec![0u8; frame_bytes];
                let mut seq = 0u64;
                loop {
                    if let Err(error) = stdout.read_exact(&mut frame) {
                        let mut detail = String::new();
                        let _ = stderr.read_to_string(&mut detail);
                        let hint = "（若系统尚未授权，请在 系统设置 → 隐私与安全性 → 屏幕录制 与 相机 中勾选 AirCast Studio 并重启应用）";
                        let message = if detail.trim().is_empty() {
                            format!("{error}{hint}")
                        } else {
                            format!("{}: {}{hint}", error, detail.trim())
                        };
                        warn!("macOS capture ended: {message}");
                        let (lock, cvar) = &*thread_shared;
                        let mut latest = lock.lock().unwrap_or_else(|p| p.into_inner());
                        latest.failure = Some(message);
                        latest.closed = true;
                        cvar.notify_all();
                        return;
                    }
                    seq += 1;
                    let (lock, cvar) = &*thread_shared;
                    let mut latest = lock.lock().unwrap_or_else(|p| p.into_inner());
                    latest.seq = seq;
                    latest.pixels.clear();
                    latest.pixels.extend_from_slice(&frame);
                    cvar.notify_all();
                }
            })
            .context("spawning capture reader")?;

        let virtual_label =
            crate::virtual_display::active_display_id() == Some(device.display_id);
        let source = monitors::describe(&device, virtual_label);
        Ok(Self {
            source,
            width,
            height,
            shared,
            child: Arc::new(Mutex::new(Some(child))),
            reader: Some(reader),
            seen: 0,
        })
    }

    pub fn source(&self) -> &CaptureSource {
        &self.source
    }

    pub fn backend_name(&self) -> &'static str {
        "ffmpeg avfoundation"
    }

    /// There is no GDI on macOS; the fallback is a no-op and the same backend
    /// answers the second probe.
    pub fn use_gdi(&mut self) -> Result<()> {
        Ok(())
    }

    pub fn probe_liveness(&mut self, timeout_ms: u32) -> Result<Option<Liveness>> {
        let mut frame = Vec::new();
        if !self.capture_frame_into(timeout_ms, &mut frame)? {
            return Ok(None);
        }
        Ok(Some(liveness::of_bgra(self.width, self.height, &frame)))
    }

    pub fn capture_frame_into(&mut self, timeout_ms: u32, data: &mut Vec<u8>) -> Result<bool> {
        // The pump calls with 0 expecting "is there a frame right now". Waiting a
        // few milliseconds lets a tick that lands just before the capture frame
        // take it instead of skipping to the next tick and halving the rate.
        let wait_ms = if timeout_ms == 0 { 16 } else { timeout_ms };
        let (lock, cvar) = &*self.shared;
        let mut latest = lock.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if latest.seq > self.seen && latest.pixels.len() == self.width as usize * self.height as usize * 4 {
                self.seen = latest.seq;
                data.clear();
                data.extend_from_slice(&latest.pixels);
                return Ok(true);
            }
            if let Some(failure) = &latest.failure {
                return Err(anyhow!("屏幕采集进程已退出：{failure}"));
            }
            if latest.closed {
                return Ok(false);
            }
            let (next, timeout) = cvar
                .wait_timeout(latest, Duration::from_millis(u64::from(wait_ms)))
                .unwrap_or_else(|p| p.into_inner());
            latest = next;
            if timeout.timed_out() {
                return Ok(false);
            }
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            *guard = None;
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
