//! Dump every AirPlay advert on the LAN: port plus the whole TXT record.
//!
//! A receiver's own broadcast says more than any probe can: the advertised port,
//! whether it publishes an AirPlay 2 identity at all, and the `features`/`flags`
//! words that decide if it takes a mirrored screen.
//!
//! Run: `cargo run --example advert_dump -- --seconds 10`

use std::time::Duration;
use mdns_sd::{ServiceDaemon, ServiceEvent};

const SERVICES: [&str; 2] = ["_airplay._tcp.local.", "_raop._tcp.local."];

fn main() {
    let seconds = std::env::args()
        .position(|a| a == "--seconds")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(10u64);

    let daemon = ServiceDaemon::new().expect("start mDNS daemon");
    let mut receivers = Vec::new();
    for service in SERVICES {
        receivers.push((
            service.to_string(),
            daemon.browse(service).expect("browse"),
        ));
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while std::time::Instant::now() < deadline {
        for (service, rx) in receivers.iter() {
            while let Ok(event) = rx.try_recv() {
                if let ServiceEvent::ServiceResolved(info) = event {
                    println!("--- {} [{}]", info.get_fullname(), service);
                    println!("    host={} port={}", info.get_hostname(), info.get_port());
                    // The .local name is not resolvable by the system resolver
                    // here, so the address in the record is how a caller reaches
                    // the receiver at all.
                    let mut addresses: Vec<_> =
                        info.get_addresses().iter().map(|a| a.to_string()).collect();
                    addresses.sort();
                    println!("    addr={}", addresses.join(","));
                    let mut keys: Vec<_> = info
                        .get_properties()
                        .iter()
                        .map(|p| (p.key().to_string(), p.val_str().to_string()))
                        .collect();
                    keys.sort();
                    for (key, value) in keys {
                        println!("    TXT {key}={value}");
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let _ = daemon.shutdown();
}
