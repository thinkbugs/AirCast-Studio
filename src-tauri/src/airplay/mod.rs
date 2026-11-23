pub mod aes;
pub mod announce;
pub mod ap2;
pub mod chacha;
pub mod control;
pub mod discovery;
pub mod fairplay;
pub mod fairplay_tables;
pub mod fpsap;
pub mod h264;
pub mod hap_session;
pub mod hap_verify;
pub mod handshake;
pub mod identity;
pub mod kdf;
pub mod mirror;
pub mod nacl;
pub mod ntp;
pub mod pair_setup;
pub mod pair_store;
pub mod pairing;
pub mod plist;
pub mod ptp;
pub mod rtsp;
pub mod rtp;
pub mod srp;
pub mod tlv;

use serde::{Deserialize, Serialize};

/// What every request on the AirPlay control port announces itself as.
///
/// macOS' receiver refuses `GET /info` with a 403 to a client that names itself
/// anything else — measured on 192.168.0.109:7000 with the same request and only
/// the User-Agent changed, four times, alternating: `AeroSend/1.0` 403, four
/// bytes of nothing; `AirPlay/320.20` 200 and the full advert plist. It is the
/// only header that differs, and the value is what Apple's own senders send.
pub const AIRPLAY_USER_AGENT: &str = "AirPlay/320.20";

/// The marker a session error carries when the receiver wants a pairing code
/// rather than a retry. The UI looks for this prefix and opens the code dialog;
/// everything after it is the message to show.
pub const NEEDS_PAIRING: &str = "NEEDS_PAIRING";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AirPlayDevice {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub device_type: String,
    pub features: u64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamConfig {
    pub device: AirPlayDevice,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub audio_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamStatistics {
    pub fps: f64,
    pub bitrate: f64,
    pub latency_ms: f64,
    pub packet_loss: f64,
    pub resolution: String,
    pub codec: String,
    pub duration_secs: u64,
    pub frames_sent: u64,
    pub bytes_sent: u64,
}

impl Default for StreamStatistics {
    fn default() -> Self {
        Self {
            fps: 0.0,
            bitrate: 0.0,
            latency_ms: 0.0,
            packet_loss: 0.0,
            resolution: "0x0".to_string(),
            codec: "H.264".to_string(),
            duration_secs: 0,
            frames_sent: 0,
            bytes_sent: 0,
        }
    }
}
