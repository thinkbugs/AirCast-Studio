//! Does this machine's SSDP probe actually reach the LAN, and from where?
//!
//! ```text
//! cargo run --release --example ssdp_probe
//! ```
//!
//! One run answers its own search the way a renderer would, but over a real
//! LAN address rather than loopback: a responder joins the group on every
//! interface, the control point probes from every interface, and the reply
//! comes back unicast. That separates "no devices nearby" from "the probe
//! never left the adapter it was bound to", which is the difference a second
//! PC with a VPN or vEthernet adapter shows.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Duration;

use aerosend::upnp::{net, ssdp};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);

/// A stand-in renderer: answer every M-SEARCH with a valid 200 advert.
fn responder(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let socket = match UdpSocket::bind("0.0.0.0:1900") {
        Ok(socket) => socket,
        Err(e) => {
            println!("RESPONDER could not bind UDP 1900 (something else owns it): {e}");
            return;
        }
    };
    for ip in net::lan_ipv4_addresses() {
        match socket.join_multicast_v4(&GROUP, &ip) {
            Ok(()) => println!("RESPONDER joined 239.255.255.250 on {ip}"),
            Err(e) => println!("RESPONDER cannot join on {ip}: {e}"),
        }
    }
    let mut buf = [0u8; 1024];
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        if let Ok((n, from)) = socket.recv_from(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]);
            if !text.starts_with("M-SEARCH") {
                continue;
            }
            println!(
                "RESPONDER answered a search from {} (bound as {}, {} bytes in)",
                from,
                socket.local_addr().map(|a| a.ip().to_string()).unwrap_or_default(),
                n
            );
            let body = "HTTP/1.1 200 OK\r\n\
                CACHE-CONTROL: max-age=1800\r\n\
                ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\
                USN: uuid:probe-box::urn:schemas-upnp-org:device:MediaRenderer:1\r\n\
                LOCATION: http://192.168.0.254:49152/desc.xml\r\n\r\n";
            // A real device answers the request's source address, which is
            // exactly the reply path a 0.0.0.0-bound probe would lose.
            let _ = socket.send_to(body.as_bytes(), from);
        }
    }
}

fn main() {
    let addresses = net::lan_ipv4_addresses();
    let probed: Vec<IpAddr> = if addresses.is_empty() {
        // The fallback path: one socket on the default route.
        vec![IpAddr::from([0, 0, 0, 0])]
    } else {
        addresses.iter().map(|ip| IpAddr::V4(*ip)).collect()
    };
    println!("INTERFACES probed from: {probed:?}");

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let responder_stop = stop.clone();
    let peer = std::thread::spawn(move || responder(responder_stop));

    // Give the responder a moment to join the group before the search lands.
    std::thread::sleep(Duration::from_millis(400));

    let found = ssdp::search(ssdp::MEDIA_RENDERER, Duration::from_secs(2));
    println!("SEARCH returned {} advertisement(s)", found.len());
    for entry in &found {
        println!(
            "  {} from {} location {}",
            entry.usn, entry.from, entry.location
        );
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = peer.join();

    if found.is_empty() {
        println!("RESULT: nothing answered, even the responder on this machine.");
        println!("RESULT: the probe does not reach the LAN address of this host — check");
        println!("RESULT: Windows Firewall on UDP 1900, or a filter driver on the adapter.");
    } else {
        println!("RESULT: the per-interface probe reaches a real socket on a LAN address.");
    }
}
