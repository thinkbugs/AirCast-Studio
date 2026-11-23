//! Which of this machine's addresses a given peer can actually reach.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use tracing::debug;

/// The source address the OS would route to `peer`, as a string.
///
/// Connecting a UDP socket does not send anything; it only asks the routing
/// table. This is what makes the media-server URL correct on a machine with a
/// VPN adapter, a Docker bridge and Wi-Fi all present: advertising
/// `127.0.0.1` or the VPN address would hand the renderer a URL it cannot
/// fetch, and the cast would fail as a blank screen on the TV.
pub fn local_ip_toward(peer: IpAddr) -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    if socket.connect(SocketAddr::new(peer, 9)).is_err() {
        // No route at all (peer on a network this host is not attached to).
        debug!("no route to {peer}");
        return None;
    }
    let addr = socket.local_addr().ok()?;
    match addr.ip() {
        IpAddr::V4(v4) => Some(v4.to_string()),
        // A v6 socket can be the route, but a renderer's URL almost never
        // carries a scope id the device can parse, so it is not usable here.
        IpAddr::V6(_) => None,
    }
}

/// A best-effort LAN address when the peer is not yet known, e.g. before a
/// scan has returned anything.
pub fn primary_lan_ip() -> Option<String> {
    // 8.8.8.8 is only used as a routing probe; no packet leaves unless the
    // default route exists, and the address is never sent to.
    local_ip_toward("192.168.0.1".parse().ok()?).or_else(|| {
        local_ip_toward("10.0.0.1".parse().ok()?).or_else(|| local_ip_toward("8.8.8.8".parse().ok()?))
    })
}

/// Every IPv4 address this machine could send a LAN probe out of.
///
/// A machine is not guaranteed to have one route to the local network. A
/// desktop with a Wi-Fi card, an Ethernet cable, a Clash/TUN proxy adapter and
/// a Hyper-V vEthernet switch has four, and the routing table chooses the one
/// with the best metric — which is often a virtual NIC that reaches no
/// renderer. Discovery has to try each address instead of trusting that choice.
///
/// Virtual adapters are kept: nothing here can tell a VPN that merely exists
/// from the vEthernet switch a bridge actually hangs off, and probing an
/// adapter that answers nothing costs one dropped datagram.
pub fn lan_ipv4_addresses() -> Vec<Ipv4Addr> {
    let interfaces = match if_addrs::get_if_addrs() {
        Ok(list) => list,
        Err(e) => {
            debug!("interface enumeration failed: {e}");
            return Vec::new();
        }
    };
    usable_probe_addresses(&interfaces)
}

/// The addresses from `interfaces` worth probing from: IPv4, not loopback.
fn usable_probe_addresses(interfaces: &[if_addrs::Interface]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = interfaces
        .iter()
        .filter_map(|iface| match &iface.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some(v4.ip),
            _ => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use if_addrs::{IfAddr, Ifv4Addr, Interface};

    fn iface(name: &str, octets: [u8; 4]) -> Interface {
        Interface {
            name: name.to_string(),
            index: None,
            #[cfg(windows)]
            adapter_name: name.to_string(),
            addr: IfAddr::V4(Ifv4Addr {
                ip: octets.into(),
                netmask: [255, 255, 255, 0].into(),
                prefixlen: 24,
                broadcast: None,
            }),
        }
    }

    #[test]
    fn keeps_the_real_nics_and_drops_loopback() {
        let list = vec![
            iface("Ethernet", [192, 168, 0, 8]),
            iface("Loopback Pseudo-Interface 1", [127, 0, 0, 1]),
            iface("vEthernet (WSL)", [172, 25, 64, 1]),
        ];
        let out = usable_probe_addresses(&list);
        // The positive anchor is Ethernet, and the virtual adapter stays: it
        // cannot be told apart from a bridge, and probing it is harmless.
        assert_eq!(
            out,
            vec![
                "172.25.64.1".parse::<Ipv4Addr>().unwrap(),
                "192.168.0.8".parse::<Ipv4Addr>().unwrap()
            ]
        );
        assert!(!out.contains(&"127.0.0.1".parse::<Ipv4Addr>().unwrap()));
    }

    #[test]
    fn one_address_per_interface_even_if_announced_twice() {
        let list = vec![
            iface("Wi-Fi", [10, 0, 0, 5]),
            iface("Wi-Fi", [10, 0, 0, 5]),
        ];
        assert_eq!(usable_probe_addresses(&list).len(), 1);
    }

    #[test]
    fn enumerates_this_machine_without_panicking() {
        // Real machine, real answer: the list may legitimately be empty on a
        // box with no IPv4 at all, but it must never contain loopback, which
        // would make every probe go nowhere.
        let out = lan_ipv4_addresses();
        assert!(!out.iter().any(|ip| ip.is_loopback()), "{out:?} includes loopback");
    }

    #[test]
    fn resolves_the_loopback_route() {
        // The positive anchor: a real route yields a real address.
        assert_eq!(local_ip_toward("127.0.0.1".parse().unwrap()).as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn answers_for_a_peer_that_exists_without_sending_anything() {
        let ip = local_ip_toward("192.168.0.1".parse().unwrap());
        // Either a routed address or nothing; never a panic and never loopback
        // for a non-loopback peer, which would make the advertised URL useless.
        if let Some(ip) = &ip {
            assert_ne!(ip, "127.0.0.1", "{ip} would not be reachable by a renderer");
            assert!(ip.parse::<IpAddr>().is_ok(), "{ip} is not an address");
        }
    }

    #[test]
    fn offers_a_lan_address_for_the_media_url() {
        let ip = primary_lan_ip();
        if let Some(ip) = &ip {
            assert!(ip.parse::<IpAddr>().is_ok(), "{ip} is not an address");
            // The URL builder refuses an empty host, so this is the guard that
            // keeps a missing address from producing `http://:8000/m/x`.
            assert!(!ip.is_empty());
        }
    }
}
