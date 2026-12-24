//! System audio capture on macOS.
//!
//! WASAPI loopback has no plain equivalent here: macOS does not expose the mix
//! output to user space without a virtual device (BlackHole and friends) or the
//! ScreenCaptureKit audio path. Until one of those is wired up this reports
//! "not available" instead of opening something that records the microphone and
//! calling it system audio. Video mirroring keeps working; RAOP audio casting
//! needs a real loopback and refuses to start.

use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug)]
pub struct PollResult {
    pub pcm: Vec<u8>,
    pub silent_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub is_float: bool,
    pub block_align: u16,
}

pub struct AudioCapture {
    format: AudioFormat,
    running: Arc<AtomicBool>,
}

impl AudioCapture {
    pub fn new() -> Result<Self> {
        Err(anyhow!(
            "macOS 上不可用：系统音频回环需要虚拟声卡或 ScreenCaptureKit（当前仅支持 Windows WASAPI）"
        ))
    }

    pub fn running_flag(&self) -> Arc<AtomicBool> {
        self.running.clone()
    }

    pub fn format(&self) -> &AudioFormat {
        &self.format
    }

    pub fn start(&self) -> Result<()> {
        Err(anyhow!("macOS 上不可用：系统音频回环"))
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn poll(&self) -> Option<PollResult> {
        None
    }
}
