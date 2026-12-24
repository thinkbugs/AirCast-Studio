#[cfg(windows)]
pub mod gdi;
pub mod liveness;
#[cfg(windows)]
#[path = "monitors.rs"]
pub mod monitors;
#[cfg(not(windows))]
#[path = "monitors_mac.rs"]
pub mod monitors;
#[cfg(windows)]
#[path = "screen.rs"]
pub mod screen;
#[cfg(not(windows))]
#[path = "screen_mac.rs"]
pub mod screen;
#[cfg(windows)]
#[path = "audio.rs"]
pub mod audio;
#[cfg(not(windows))]
#[path = "audio_mac.rs"]
pub mod audio;
pub mod audio_encoder;
pub mod adts;
pub mod encoder;
