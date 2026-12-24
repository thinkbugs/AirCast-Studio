//! The DLNA player surface on platforms without Media Foundation.
//!
//! The DLNA control plane (`dlna.rs`) only ever touches [`Transport`], which is
//! what makes it testable with a recorder and what keeps this file small. On
//! Windows the real player is `IMFMediaEngine` (see `player.rs`); macOS has no
//! Media Foundation, and the native replacement (AVPlayer) is not wired up yet,
//! so the renderer refuses to start instead of claiming a playback that cannot
//! happen. The protocol layer, the SOAP shapes and the tests stay the same.

use crate::receiver::error::{CastError, CastResult};
use crate::receiver::track::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No source has been set.
    Idle,
    /// A source has been set and is not playing yet.
    Loading,
    Playing,
    Paused,
    Stopped,
    Ended,
    Error,
}

/// The snapshot the control plane answers SOAP from.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub phase: Phase,
    pub uri: Option<String>,
    /// Seconds. Zero when the source has no known duration.
    pub position: f64,
    pub duration: f64,
    /// 0.0–1.0.
    pub volume: f64,
    pub muted: bool,
    pub error: Option<String>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            uri: None,
            position: 0.0,
            duration: 0.0,
            volume: 0.5,
            muted: false,
            error: None,
        }
    }
}

/// What every receiver protocol can ask its player to do.
pub trait Transport: Send + Sync {
    fn load(&self, uri: &str) -> CastResult<()>;
    fn play(&self) -> CastResult<()>;
    fn pause(&self) -> CastResult<()>;
    fn stop(&self) -> CastResult<()>;
    fn seek(&self, seconds: f64) -> CastResult<()>;
    fn set_volume(&self, volume: f64) -> CastResult<()>;
    fn set_mute(&self, muted: bool) -> CastResult<()>;
    fn state(&self) -> PlaybackState;
    fn set_next(&self, _uri: &str) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to hold a next source"))
    }
    fn next(&self) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to advance"))
    }
    fn previous(&self) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to step back"))
    }
    fn has_next(&self) -> bool {
        false
    }
    fn current(&self) -> Option<Track> {
        self.state().uri.as_deref().map(Track::from_uri)
    }
    fn present(&self, _rect: Option<(i32, i32, i32, i32)>) -> CastResult<()> {
        Ok(())
    }
    fn bounds(&self, _rect: (i32, i32, i32, i32)) -> CastResult<()> {
        Ok(())
    }
}

/// Why the renderer cannot play on this platform.
pub const NO_PLAYER: &str = "DLNA 接收播放暂不支持 macOS";
