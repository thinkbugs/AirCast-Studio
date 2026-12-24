//! The receiving side of this app: AirPlay mirror and audio, the browser
//! sender's WebSocket channel, and the DLNA renderer.
//!
//! Layering: `airplay`, `browser` and `dlna` are wire protocols and know nothing
//! about Tauri or this app's UI. `runtime` owns the receiver processes, the mDNS
//! advertisement and the frame channels that carry H.264 to the preview, and
//! `stage` is the window the picture is shown in.

pub mod airplay;
pub mod browser;
pub(crate) mod discovery;
pub mod dlna;
pub mod error;
#[cfg(windows)]
pub mod player;
#[cfg(not(windows))]
#[path = "player_mac.rs"]
pub mod player;
pub mod runtime;
pub mod stage;
pub mod track;
