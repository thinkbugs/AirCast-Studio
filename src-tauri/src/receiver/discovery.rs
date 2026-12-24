//! The two socket primitives the receiver's responder needs.
//!
//! The sending side of this app has its own discovery (`crate::airplay::discovery`,
//! mdns-sd based). The receiver needs the opposite thing: a raw multicast socket
//! it can join groups on and send answers from, on every wire the machine has.
//! That is why this module exists separately instead of widening the sender's.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;
use tracing::warn;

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
/// Windows: `SO_REUSEADDR` before `bind` is what lets this process and Bonjour
/// hold 5353 at the same time. macOS/BSD gives `SO_REUSEADDR` no such power
/// for two processes on one port — without `SO_REUSEPORT` the bind fails with
/// EADDRINUSE against the system mDNSResponder, which is the "i/o error" the
/// AirPlay receiver showed on a Mac.
pub(crate) fn multicast_socket(port: u16, group: Ipv4Addr, ttl: u32) -> CastResult<UdpSocket> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(|error| {
        note(format!("multicast socket({port}): create failed: {error}"));
        CastError::Io
    })?;
    sock.set_reuse_address(true).map_err(|error| {
        note(format!("multicast socket({port}): SO_REUSEADDR failed: {error}"));
        CastError::Io
    })?;
    #[cfg(unix)]
    sock.set_reuse_port(true).map_err(|error| {
        note(format!("multicast socket({port}): SO_REUSEPORT failed: {error}"));
        CastError::Io
    })?;
    sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())
        .map_err(|error| {
            note(format!("multicast socket({port}): bind failed: {error}"));
            CastError::Io
        })?;

    let mut interfaces = interface_addresses();
    if interfaces.is_empty() {
        interfaces.push(primary_interface());
    }
    let primary = interfaces[0];
    let mut joined = false;
    for interface in &interfaces {
        match sock.join_multicast_v4(&group, interface) {
            Ok(()) => joined = true,
            Err(error) => note(format!(
                "multicast socket({port}): join {group} on {interface} failed: {error}"
            )),
        }
    }
    if !joined {
        // A route that leaves through an interface the list did not rank first
        // (a VPN tunnel, a newly attached adapter) still has a default; let the
        // stack pick it before giving up.
        match sock.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED) {
            Ok(()) => joined = true,
            Err(error) => note(format!(
                "multicast socket({port}): join {group} on default interface failed: {error}"
            )),
        }
    }
    if !joined {
        return Err(CastError::Io);
    }
    if !primary.is_unspecified() {
        if let Err(error) = sock.set_multicast_if_v4(&primary) {
            note(format!(
                "multicast socket({port}): outbound interface {primary} failed: {error}"
            ));
        }
    }
    sock.set_multicast_ttl_v4(ttl).map_err(|error| {
        note(format!("multicast socket({port}): TTL failed: {error}"));
        CastError::Io
    })?;
    // Loopback keeps two receivers on one machine able to see each other.
    sock.set_multicast_loop_v4(true).map_err(|error| {
        note(format!("multicast socket({port}): loopback failed: {error}"));
        CastError::Io
    })?;
    sock.set_nonblocking(true).map_err(|error| {
        note(format!("multicast socket({port}): nonblocking failed: {error}"));
        CastError::Io
    })?;
    if let Ok(mut slot) = LAST_SOCKET_ERROR.lock() {
        *slot = None;
    }
    Ok(sock.into())
}

/// The last multicast socket failure, already formatted with its OS error.
/// The receiver start path appends it to the UI message so a bind or join
/// failure on a Mac names the errno instead of a bare "i/o error".
static LAST_SOCKET_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn note(message: String) {
    warn!("{message}");
    if let Ok(mut slot) = LAST_SOCKET_ERROR.lock() {
        *slot = Some(message);
    }
}

pub(crate) fn last_socket_error() -> Option<String> {
    LAST_SOCKET_ERROR.lock().ok().and_then(|slot| slot.clone())
}
