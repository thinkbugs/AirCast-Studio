use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

const AIRPLAY_SERVICE: &str = "_airplay._tcp.local.";
const RAOP_SERVICE: &str = "_raop._tcp.local.";

#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub device_type: String,
    pub properties: HashMap<String, String>,
}

impl DiscoveredDevice {
    /// Whether this advert offers a screen, not just a speaker.
    ///
    /// Mirroring is keyed on the receiver publishing its Ed25519 identity as
    /// `pk`: the AirPlay 2 handshake signs a pair-verify challenge with it, so a
    /// sender cannot establish a session with an advert that has no identity to
    /// verify against. Speaker-only and manually entered devices have none.
    pub fn mirrors_screen(&self) -> bool {
        self.device_type == "airplay"
            && self
                .properties
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case("pk") && !value.is_empty())
    }

    /// The identity this advert names for the device behind it.
    ///
    /// `pk` is the same key in a device's `_airplay._tcp` and `_raop._tcp`
    /// adverts, so it is what says "these two cards are one receiver" — the
    /// port numbers in them are not, and on Android cast apps they move every
    /// launch.
    pub fn identity(&self) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("pk"))
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    }
}

/// The endpoints a mirroring session on this card may dial, in the order it
/// should try them.
///
/// A receiver that publishes both adverts can have its mirroring module on
/// either port, and they are not always the port the mirroring advert names:
/// measured on 当贝投屏I7, `_airplay._tcp` advertised 37867, which no socket in
/// the whole IPv4 port space was listening on, while `_raop._tcp`'s 40479
/// answered `GET /info` with a plist that had a `displays` entry in it — the
/// mirror module was on the speaker's port the entire time. The card the user
/// clicked still decides the dialect; this only widens where it is looked for.
pub fn mirror_endpoints(device: &DiscoveredDevice, known: &[DiscoveredDevice]) -> Vec<(String, u16)> {
    let mut endpoints = vec![(device.host.clone(), device.port)];
    let identity = device.identity();
    for sibling in known {
        if sibling.id == device.id || sibling.host != device.host {
            continue;
        }
        // Without an identity there is no evidence that two adverts on one host
        // are one device: a shared box runs several receivers at once.
        if identity.is_none() || sibling.identity() != identity {
            continue;
        }
        let endpoint = (sibling.host.clone(), sibling.port);
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
    }
    endpoints
}

pub struct DiscoveryService {
    daemon: Arc<ServiceDaemon>,
    devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    /// Which device each advertised name turned into. mDNS reports a service
    /// going away by its full name, while the list is keyed by `host:port:type`,
    /// so without this map the loss of a receiver never reaches the UI and the
    /// card of a device that has been off for an hour stays clickable.
    names: Arc<Mutex<HashMap<String, String>>>,
    tx: Option<mpsc::Sender<DiscoveryEvent>>,
}

#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    DeviceFound(DiscoveredDevice),
    /// The `DiscoveredDevice::id` of the advert that just went away.
    DeviceLost(String),
}

impl DiscoveryService {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let daemon = ServiceDaemon::new()?;
        Ok(Self {
            daemon: Arc::new(daemon),
            devices: Arc::new(Mutex::new(HashMap::new())),
            names: Arc::new(Mutex::new(HashMap::new())),
            tx: None,
        })
    }

    pub fn start(&mut self) -> mpsc::Receiver<DiscoveryEvent> {
        let (tx, rx) = mpsc::channel(32);
        self.tx = Some(tx.clone());
        self.browse_service(AIRPLAY_SERVICE, "airplay", tx.clone());
        self.browse_service(RAOP_SERVICE, "raop", tx);
        info!("mDNS discovery started");
        rx
    }

    fn browse_service(
        &self,
        service_type: &str,
        device_type: &str,
        tx: mpsc::Sender<DiscoveryEvent>,
    ) {
        let receiver = match self.daemon.browse(service_type) {
            Ok(r) => r,
            Err(e) => {
                error!("Failed to browse {}: {}", service_type, e);
                return;
            }
        };

        let devices = Arc::clone(&self.devices);
        let names = Arc::clone(&self.names);
        let dtype = device_type.to_string();

        std::thread::spawn(move || {
            while let Ok(event) = receiver.recv() {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let device = service_info_to_device(&info, &dtype);
                        let id = device.id.clone();
                        let full_name = info.get_fullname().to_string();
                        debug!("Device resolved: {} at {}:{}", device.name, device.host, device.port);

                        // A receiver that re-advertises its instance name with a
                        // different port has moved its endpoint — Android cast apps
                        // do this on every launch — so the card built on the old
                        // address is already dead and the fresh one must replace it.
                        // Without this, the name map below keeps only the newest id
                        // and the expiry of the old advert would remove *that*, which
                        // evicts the live card and leaves the dead one on screen.
                        let superseded = names
                            .lock()
                            .ok()
                            .and_then(|mut known| superseded_id(&mut known, full_name, id.clone()));
                        if let Some(stale) = &superseded {
                            info!(
                                "Receiver moved its endpoint: {} replaces {}",
                                id, stale
                            );
                            if let Ok(mut devs) = devices.lock() {
                                devs.remove(stale);
                            }
                            let _ = tx.blocking_send(DiscoveryEvent::DeviceLost(stale.clone()));
                        }
                        if let Ok(mut devs) = devices.lock() {
                            devs.insert(id, device.clone());
                        }
                        let _ = tx.blocking_send(DiscoveryEvent::DeviceFound(device));
                    }
                    ServiceEvent::ServiceRemoved(_service_type, full_name) => {
                        debug!("Device removed: {}", full_name);
                        let id = names.lock().ok().and_then(|mut known| known.remove(&full_name));
                        if let (Ok(mut devs), Some(id)) = (devices.lock(), id.as_ref()) {
                            devs.remove(id);
                        }
                        // A name we never resolved has no device behind it in
                        // this list, so only a known id is announced as lost.
                        if let Some(id) = id {
                            let _ = tx.blocking_send(DiscoveryEvent::DeviceLost(id));
                        }
                    }
                    ServiceEvent::SearchStarted(st) => {
                        debug!("Search started for {}", st);
                    }
                    ServiceEvent::SearchStopped(st) => {
                        debug!("Search stopped for {}", st);
                    }
                    _ => {}
                }
            }
        });
    }

    pub fn stop(&self) {
        if let Err(e) = self.daemon.shutdown() {
            warn!("Failed to stop mDNS daemon: {}", e);
        }
        info!("mDNS discovery stopped");
    }

    pub fn get_devices(&self) -> Vec<DiscoveredDevice> {
        self.devices
            .lock()
            .map(|d| d.values().cloned().collect())
            .unwrap_or_default()
    }
}

/// The endpoint a fresh advert of a service instance name replaces, if any.
///
/// A receiver that re-publishes under a name it already used with a *different*
/// port has moved: the address behind the previous id is no longer listening, so
/// keeping that card would offer the operator a dead endpoint forever, and letting
/// the old advert's expiry remove the *new* id would evict the live one.
/// The instance name is what identifies the receiver here, not its address.
fn superseded_id(
    known: &mut HashMap<String, String>,
    full_name: String,
    id: String,
) -> Option<String> {
    let previous = known.insert(full_name, id.clone())?;
    (previous != id).then_some(previous)
}

fn service_info_to_device(info: &ServiceInfo, device_type: &str) -> DiscoveredDevice {
    let host = preferred_address(info.get_addresses().iter().copied())
        .map(|a| a.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let port = info.get_port();

    let name = info
        .get_property("name")
        .or_else(|| info.get_property("am"))
        .map(|v| v.val_str().to_string())
        .unwrap_or_else(|| info.get_fullname().to_string());

    let mut properties = HashMap::new();
    for prop in info.get_properties().iter() {
        properties.insert(prop.key().to_string(), prop.val_str().to_string());
    }

    let id = format!("{}:{}:{}", host, port, device_type);

    DiscoveredDevice {
        id,
        name,
        host: host.trim_start_matches('.').to_string(),
        port,
        device_type: device_type.to_string(),
        properties,
    }
}

/// The address worth dialling out of everything a service announced.
///
/// A receiver on the same LAN usually answers on both families, and its
/// link-local IPv6 (`fe80::…`) is the one mDNS reports first. That address is
/// only reachable with a zone id naming the interface, which `mdns_sd` does not
/// carry, so taking it produces a session that fails with a name-resolution
/// error the operator cannot act on. IPv4 wins; IPv6 is used when it is all the
/// advert has.
fn preferred_address(
    addresses: impl IntoIterator<Item = std::net::IpAddr>,
) -> Option<std::net::IpAddr> {
    let addresses: Vec<_> = addresses.into_iter().collect();
    addresses
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addresses.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn a_link_local_ipv6_never_beats_an_ipv4() {
        let link_local: IpAddr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x7268, 0x72d1, 0x7d24, 0x1).into();
        let v4: IpAddr = Ipv4Addr::new(192, 168, 0, 109).into();
        // The order mDNS happens to report is not a reason to lose the session.
        assert_eq!(preferred_address([link_local, v4]), Some(v4));
        assert_eq!(preferred_address([v4, link_local]), Some(v4));
    }

    #[test]
    fn an_ipv6_only_advert_is_still_offered() {
        let global: IpAddr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into();
        assert_eq!(preferred_address([global]), Some(global));
        assert_eq!(preferred_address(Vec::<IpAddr>::new()), None);
    }

    fn device(device_type: &str, properties: &[(&str, &str)]) -> DiscoveredDevice {
        DiscoveredDevice {
            id: format!("192.168.1.5:7000:{device_type}"),
            name: "Test".to_string(),
            host: "192.168.1.5".to_string(),
            port: 7000,
            device_type: device_type.to_string(),
            properties: properties
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn an_airplay_advert_with_an_identity_offers_a_screen() {
        assert!(device("airplay", &[("pk", "AQAAAAoAAAAcAAAA")]).mirrors_screen());
    }

    #[test]
    fn a_speaker_or_an_identity_less_advert_does_not() {
        // Pair-verify signs a challenge with this key; without one there is
        // nothing to verify, so the mirroring handshake cannot start.
        assert!(!device("raop", &[("pk", "AQAAAAoAAAAcAAAA")]).mirrors_screen());
        assert!(!device("airplay", &[("features", "0x1E5A7FFFF7,0x1E")]).mirrors_screen());
        assert!(!device("airplay", &[("pk", "")]).mirrors_screen());
        // A typed-in address has no TXT records at all.
        assert!(!device("airplay", &[("manual", "true")]).mirrors_screen());
    }

    #[test]
    fn the_identity_key_is_matched_whatever_case_the_advert_uses() {
        assert!(device("airplay", &[("PK", "AQAAAAoAAAAcAAAA")]).mirrors_screen());
    }

    #[test]
    fn a_re_published_port_replaces_the_endpoint_it_was_built_on() {
        let mut known = HashMap::new();
        let name = "当贝投屏I7._airplay._tcp.local.".to_string();
        // The first advert is a new card, not a replacement.
        assert_eq!(
            superseded_id(&mut known, name.clone(), "192.168.0.37:39069:airplay".into()),
            None
        );
        // The same receiver advertising a different port retires the old address.
        assert_eq!(
            superseded_id(&mut known, name.clone(), "192.168.0.37:37867:airplay".into()),
            Some("192.168.0.37:39069:airplay".to_string())
        );
        // And a repeat of the advert we already hold is not a move.
        assert_eq!(
            superseded_id(&mut known, name, "192.168.0.37:37867:airplay".into()),
            None
        );
    }

    /// A device as one advert names it, with the two fields the endpoint search
    /// reads.
    fn advert(host: &str, port: u16, device_type: &str, identity: Option<&str>) -> DiscoveredDevice {
        let mut properties = HashMap::new();
        if let Some(pk) = identity {
            properties.insert("pk".to_string(), pk.to_string());
        }
        if device_type == "airplay" {
            properties.insert("model".to_string(), "AppleTV2,1".to_string());
        }
        DiscoveredDevice {
            id: format!("{host}:{port}:{device_type}"),
            name: "当贝投屏I7".to_string(),
            host: host.to_string(),
            port,
            device_type: device_type.to_string(),
            properties,
        }
    }

    /// The mirror card's own port is the first thing tried, and the same
    /// device's other advert is the second: measured on 当贝投屏I7, the port on
    /// the `_airplay` advert had no listener while the `_raop` port answered
    /// `GET /info` with a `displays` entry.
    #[test]
    fn a_mirror_card_also_offers_the_port_of_its_other_advert() {
        let card = advert("192.168.0.37", 37867, "airplay", Some("b07727d6"));
        let speaker = advert("192.168.0.37", 40479, "raop", Some("b07727d6"));
        assert_eq!(
            mirror_endpoints(&card, &[speaker]),
            vec![
                ("192.168.0.37".to_string(), 37867),
                ("192.168.0.37".to_string(), 40479),
            ],
            "the advertised port is still the first one tried"
        );
    }

    /// Two receivers on one host are not one receiver, and a card that named no
    /// identity has nothing to match on. Without these, a dead port on the TV
    /// would send the session to the speaker next door.
    #[test]
    fn another_identity_or_an_other_host_is_not_the_same_receiver() {
        let card = advert("192.168.0.37", 37867, "airplay", Some("b07727d6"));
        let neighbours = [
            advert("192.168.0.37", 40479, "raop", Some("1c3b6ec2")),
            advert("192.168.0.109", 7000, "raop", Some("b07727d6")),
            advert("192.168.0.37", 39069, "raop", None),
        ];
        assert_eq!(
            mirror_endpoints(&card, &neighbours),
            vec![("192.168.0.37".to_string(), 37867)],
            "only the same device's other advert joins the list"
        );

        // A typed-in address has no TXT records, so it has only its own port.
        let manual = advert("192.168.0.37", 7000, "airplay", None);
        assert_eq!(
            mirror_endpoints(&manual, &[advert("192.168.0.37", 40479, "raop", Some("b07727d6"))]),
            vec![("192.168.0.37".to_string(), 7000)]
        );
    }
}
