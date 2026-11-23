//! The identity this sender reports about itself, and the compatibility switch
//! that lets a test replace it with what an Apple device reports.
//!
//! AirPlay has no proof of sender identity. A receiver sees only fields the
//! sender chooses: the `User-Agent`, the SDP's origin and `a=Tool:` line, the
//! plist's `model`/`name`/`sourceVersion`. Most receivers ignore all of them;
//! some read one and refuse a stream that names a client they were not written
//! to accept. The only way to tell which field a particular receiver reads is to
//! change one field at a time on an otherwise identical request — which needs a
//! lever that is off by default, because every receiver this product already
//! works with is served by the identity it currently sends.
//!
//! The values are not invented. `AirPlay/620.8.2`, `DACP-ID` and `Active-Remote`
//! are what a real iPhone put on every request of a mirror session captured by
//! this binary's own receiver (`.verify/lebo-receiver-dump.txt`, 2026-11-06):
//!
//! ```text
//! GET /info RTSP/1.0
//! CSeq: 0
//! DACP-ID: E84F695E1D2E858C
//! Active-Remote: 362498436
//! User-Agent: AirPlay/620.8.2
//! ```
//!
//! The SDP lines have no capture behind them — that iPhone chose the AirPlay 2
//! leg, where no `ANNOUNCE` is sent — so they are defaults with the same shape as
//! the Apple announcements this receiver line was built for, and each is
//! individually replaceable from the environment so a sweep does not need a
//! rebuild.
//!
//! Switching is one variable, and it changes only what the receiver is *told*:
//!
//! ```text
//! AEROSEND_AP1_IDENTITY=1
//! AEROSEND_IDENTITY_UA=AirPlay/620.8.2      AEROSEND_IDENTITY_TOOL=AirPlayX6.2
//! AEROSEND_IDENTITY_ORIGIN=iPhone           AEROSEND_IDENTITY_SESSION=Public
//! ```
//!
//! Unset, [`current`] returns `None` and every request carries exactly the fields
//! it carried before. The identity is per-process, not per-receiver: it exists to
//! run one differential cell against one box, and the log line it emits names
//! what went out so a session reports which identity it used.

use std::sync::OnceLock;

/// The fields a receiver is allowed to see about the sender.
#[derive(Debug, Clone)]
pub struct Identity {
    /// The `User-Agent` for every control request, replacing the product's own.
    pub user_agent: String,
    /// The `a=Tool:` value in an `ANNOUNCE` body.
    pub tool: String,
    /// The `o=` owner in an `ANNOUNCE` body.
    pub origin: String,
    /// The `s=`/`i=` session name in an `ANNOUNCE` body.
    pub session: String,
    /// The `DACP-ID` header: sixteen uppercase hex digits on an Apple device.
    pub dacp_id: String,
    /// The `Active-Remote` header: a decimal identifier of the remote controller.
    pub active_remote: String,
}

impl Identity {
    /// The Apple-shaped profile, with every field open to an environment override
    /// so a sweep can move one variable at a time without a rebuild.
    fn apple() -> Self {
        Self {
            user_agent: override_or("AEROSEND_IDENTITY_UA", "AirPlay/620.8.2"),
            tool: override_or("AEROSEND_IDENTITY_TOOL", "AirPlayX6.2"),
            origin: override_or("AEROSEND_IDENTITY_ORIGIN", "iPhone"),
            session: override_or("AEROSEND_IDENTITY_SESSION", "Public"),
            dacp_id: dacp_id(),
            active_remote: active_remote(),
        }
    }
}

/// The identity in force for this process, or `None` when the switch is unset.
///
/// Read once: an identity that changed between the `ANNOUNCE` and the `SETUP` of
/// one session would describe two different senders to one receiver, which is the
/// question the switch is meant to answer.
pub fn current() -> Option<&'static Identity> {
    static IDENTITY: OnceLock<Option<Identity>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            let on = std::env::var_os("AEROSEND_AP1_IDENTITY").is_some();
            if !on {
                return None;
            }
            let identity = Identity::apple();
            tracing::warn!(
                "the Apple-shaped sender identity is in force for every control request: \
                 User-Agent {}, DACP-ID {}, Active-Remote {}, and an ANNOUNCE that says \
                 o={} s={} a=Tool: {}",
                identity.user_agent,
                identity.dacp_id,
                identity.active_remote,
                identity.origin,
                identity.session,
                identity.tool,
            );
            Some(identity)
        })
        .as_ref()
}

/// The `User-Agent` to send: the identity's, or the caller's own if no identity
/// was asked for.
pub fn user_agent<'a>(default: &'a str, identity: Option<&'a Identity>) -> &'a str {
    identity
        .map(|identity| identity.user_agent.as_str())
        .unwrap_or(default)
}

/// The headers that name the remote controller, empty unless an identity is in
/// force. An Apple device repeats the same pair on every request of a session.
pub fn controller_headers(identity: Option<&Identity>) -> Vec<(&'static str, String)> {
    match identity {
        Some(identity) => vec![
            ("DACP-ID", identity.dacp_id.clone()),
            ("Active-Remote", identity.active_remote.clone()),
        ],
        None => Vec::new(),
    }
}

fn override_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Sixteen uppercase hex digits — eight bytes — the shape an iPhone's `DACP-ID`
/// has (`E84F695E1D2E858C` in the capture).
fn dacp_id() -> String {
    override_or("AEROSEND_IDENTITY_DACP", &{
        (0..8)
            .map(|_| format!("{:02X}", rand::random::<u8>()))
            .collect::<String>()
    })
}

/// A decimal controller id, the shape an iPhone's `Active-Remote` has.
fn active_remote() -> String {
    override_or("AEROSEND_IDENTITY_ACTIVE_REMOTE", &rand::random::<u32>().to_string())
}

/// The stream-description fields an Apple sender puts in its SETUP plists.
///
/// These are not identity in the narrow sense — a receiver reads them as the
/// description of the stream it is being asked to open: the timeline stages it
/// will be told about, the latency the sender is working to, and the device the
/// stream comes from. The capture in §11 of
/// `docs/TEST-REPORT-lebo-pairing-signer.md` is the source for every default
/// here, so the question this answers is what a receiver does with a request that
/// describes its stream the way Apple's own senders do.
#[derive(Debug, Clone)]
pub struct AppleFields {
    /// `sessionUUID`: one per session, so a receiver can bind its state to it.
    pub session_uuid: String,
    pub os_name: String,
    pub os_version: String,
    pub os_build_version: String,
    pub source_version: String,
    pub internal_build: bool,
    /// `deviceID`: on the captured iPhone the Wi‑Fi MAC, uppercase.
    pub device_id: String,
    /// `macAddress`: a second, locally administered address — not the same one.
    pub mac_address: String,
    pub model: String,
    pub name: String,
    /// `latencyMs` in the video stream, the latency the sender is aiming at.
    pub latency_ms: i64,
    /// The five timeline sampling points the captured `timestampInfo` names.
    pub timestamp_stages: [&'static str; 5],
}

impl AppleFields {
    pub(crate) fn apple() -> Self {
        Self {
            session_uuid: uuid::Uuid::new_v4().to_string(),
            os_name: override_or("AEROSEND_FIELDS_OS_NAME", "iPhone OS"),
            os_version: override_or("AEROSEND_FIELDS_OS_VERSION", "15.8.8"),
            os_build_version: override_or("AEROSEND_FIELDS_OS_BUILD", "19H422"),
            source_version: override_or("AEROSEND_FIELDS_SOURCE_VERSION", "620.8.2"),
            internal_build: false,
            device_id: override_or("AEROSEND_FIELDS_DEVICE_ID", "84:41:67:2C:33:ED"),
            mac_address: override_or("AEROSEND_FIELDS_MAC_ADDRESS", "92:D2:4B:5B:24:C3"),
            model: override_or("AEROSEND_FIELDS_MODEL", "iPhone9,2"),
            name: override_or("AEROSEND_FIELDS_NAME", "iPhone"),
            latency_ms: override_or("AEROSEND_FIELDS_LATENCY_MS", "100")
                .parse()
                .unwrap_or(100),
            timestamp_stages: ["SubSu", "BePxT", "AfPxT", "BefEn", "EmEnc"],
        }
    }
}

/// The Apple stream-description fields in force for this process, or `None`.
///
/// Its own switch, separate from [`current`]: the two answer different questions,
/// and a cell that moved both at once could not say which one the receiver
/// reacted to. Unset, every SETUP carries exactly what it carried before.
pub fn fields() -> Option<&'static AppleFields> {
    static FIELDS: OnceLock<Option<AppleFields>> = OnceLock::new();
    FIELDS
        .get_or_init(|| {
            let on = std::env::var_os("AEROSEND_AP1_APPLE_FIELDS").is_some();
            if !on {
                return None;
            }
            let fields = AppleFields::apple();
            tracing::warn!(
                "AEROSEND_AP1_APPLE_FIELDS is in force: the SETUP plists carry sessionUUID {}, \
                 osName {} {} ({}), sourceVersion {}, deviceID {}, macAddress {}, model {}, \
                 name {}, and a video stream that declares latencyMs {} with the timeline stages \
                 {:?}",
                fields.session_uuid,
                fields.os_name,
                fields.os_version,
                fields.os_build_version,
                fields.source_version,
                fields.device_id,
                fields.mac_address,
                fields.model,
                fields.name,
                fields.latency_ms,
                fields.timestamp_stages,
            );
            Some(fields)
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch is off unless the variable is there, and the two header helpers
    /// are empty when it is — which is what "does not affect what works already"
    /// has to mean at this level.
    #[test]
    fn no_identity_is_asked_for_by_default() {
        // `current` caches, so this asserts the helpers rather than the process
        // environment: with no identity, nothing extra is reported.
        assert!(controller_headers(None).is_empty());
        assert_eq!(user_agent("AirPlay/320.20", None), "AirPlay/320.20");
        let identity = Identity {
            user_agent: "AirPlay/620.8.2".to_string(),
            tool: "AirPlayX6.2".to_string(),
            origin: "iPhone".to_string(),
            session: "Public".to_string(),
            dacp_id: "E84F695E1D2E858C".to_string(),
            active_remote: "362498436".to_string(),
        };
        assert_eq!(user_agent("AirPlay/320.20", Some(&identity)), "AirPlay/620.8.2");
        let headers = controller_headers(Some(&identity));
        assert_eq!(
            headers,
            vec![
                ("DACP-ID", "E84F695E1D2E858C".to_string()),
                ("Active-Remote", "362498436".to_string()),
            ]
        );
    }

    /// The generated `DACP-ID` keeps the captured shape: sixteen uppercase hex
    /// digits, and `Active-Remote` a decimal number.
    #[test]
    fn the_generated_controller_ids_keep_the_captured_shape() {
        let id = dacp_id();
        assert_eq!(id.len(), 16, "{id}");
        assert!(
            id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()),
            "{id}"
        );
        assert!(
            active_remote()
                .chars()
                .all(|c| c.is_ascii_digit()),
            "{}",
            active_remote()
        );
    }

    /// The stream-description defaults are the captured iPhone's, and the one
    /// value the plists carry per session is a fresh UUID.
    #[test]
    fn the_captured_stream_fields_keep_their_shape() {
        let fields = AppleFields::apple();
        assert_eq!(
            fields.timestamp_stages,
            ["SubSu", "BePxT", "AfPxT", "BefEn", "EmEnc"]
        );
        assert_eq!(fields.latency_ms, 100);
        assert_eq!(fields.session_uuid.len(), 36, "{}", fields.session_uuid);
        assert_eq!(uuid::Uuid::parse_str(&fields.session_uuid).map(|_| ()), Ok(()));
        assert_ne!(fields.device_id, fields.mac_address);
    }
}
