//! The two socket primitives the receiver's responder needs.
//!
//! The sending side of this app has its own discovery (`crate::airplay::discovery`,
//! mdns-sd based). The receiver needs the opposite thing: a raw multicast socket
//! it can join groups on and send answers from, on every wire the machine has.
//! That is why this module exists separately instead of widening the sender's.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use super::error::{CastError, CastResult};

pub const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const SSDP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
pub const SSDP_PORT: u16 = 1900;

/// The IPv4 address the default route leaves from.
///
/// A UDP `connect` performs no I/O; its `local_addr` is the source address the
/// routing table picked. On a machine with a hypervisor switch this is the
/// difference between asking the LAN and asking a network nobody is on.
pub fn primary_interface() -> Ipv4Addr {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80))?;
            socket.local_addr()
        })
        .ok()
        .and_then(|addr| match addr.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

/// Every IPv4 address this machine can receive on, the default route's first.
///
/// A multicast group joined on one adapter is deaf on the other, so the
/// responder has to answer on all of them; only the adapter table lists them.
fn interface_addresses() -> Vec<Ipv4Addr> {
    let mut found: Vec<Ipv4Addr> = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for interface in list {
            if let IpAddr::V4(ip) = interface.addr.ip() {
                if !ip.is_loopback() && !found.contains(&ip) {
                    found.push(ip);
                }
            }
        }
    }
    let primary = primary_interface();
    if !primary.is_unspecified() {
        found.retain(|ip| *ip != primary);
        found.insert(0, primary);
    }
    found
}

/// A UDP socket bound to `port`, joined to `group` on every wire.
///
/// `SO_REUSEADDR` must precede `bind` on Windows: it is what lets this process
/// and Bonjour hold 5353 at the same time.
pub(crate) fn multicast_socket(port: u16, group: Ipv4Addr, ttl: u32) -> CastResult<UdpSocket> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(|_| CastError::Io)?;
    sock.set_reuse_address(true).map_err(|_| CastError::Io)?;
    sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())
        .map_err(|_| CastError::Io)?;

    let mut interfaces = interface_addresses();
    if interfaces.is_empty() {
        interfaces.push(primary_interface());
    }
    let primary = interfaces[0];
    for (index, interface) in interfaces.iter().enumerate() {
        if index > 0 {
            let _ = sock.join_multicast_v4(&group, interface);
        } else if sock.join_multicast_v4(&group, interface).is_err() {
            return Err(CastError::Io);
        }
    }
    if !primary.is_unspecified() {
        sock.set_multicast_if_v4(&primary)
            .map_err(|_| CastError::Io)?;
    }
    sock.set_multicast_ttl_v4(ttl).map_err(|_| CastError::Io)?;
    // Loopback keeps two receivers on one machine able to see each other.
    sock.set_multicast_loop_v4(true).map_err(|_| CastError::Io)?;
    sock.set_nonblocking(true).map_err(|_| CastError::Io)?;
    Ok(sock.into())
}
