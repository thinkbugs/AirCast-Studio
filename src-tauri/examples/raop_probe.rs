//! Ask one port, in every framing an AirPlay receiver is known to speak, what
//! it will take.
//!
//! ```text
//! cargo run --release --example raop_probe -- 192.168.0.37:40479
//! cargo run --release --example raop_probe -- 192.168.0.37:40479 /info   # one step
//! ```
//!
//! A receiver that publishes `_raop._tcp` and answers RTSP is an AirTunes
//! server; whether it also carries mirroring is a different question, and the
//! only honest way to ask it is to put each candidate request on the wire
//! separately. Each probe gets its own connection: a refusal poisons a socket
//! more often than it answers, and a shared socket turns one "no" into a
//! cascade of timeouts that look like a dead device.
//!
//! The filter argument exists because some receivers do not survive the whole
//! list: a third-party AirPlay module that crashes on the request it cannot
//! parse loses every later row of this table, and the row that was lost is the
//! answer that matters. One label at a time, on a fresh receiver, is the only
//! way to tell "it refused" from "it died". `AEROPROBE_VERBOSE=1` prints the
//! whole reply plist instead of its key names.

use aerosend::airplay::control::Control;
use aerosend::airplay::plist::Plist;
use std::time::Duration;

/// A LAN peer that is going to answer answers in milliseconds; anything slower
/// than this is a device that did not understand the request.
const DEADLINE: Duration = Duration::from_millis(2500);

fn plist_ct() -> String {
    "application/x-apple-binary-plist".to_string()
}

fn octet_ct() -> String {
    "application/octet-stream".to_string()
}

fn ua() -> String {
    "AirPlay/911.7.1".to_string()
}

fn verbose() -> bool {
    std::env::var_os("AEROPROBE_VERBOSE").is_some()
}

fn describe(label: &str, outcome: Result<aerosend::airplay::control::Response, anyhow::Error>) {
    match outcome {
        Ok(response) => {
            let body = &response.body;
            let summary = match Plist::parse(body) {
                Ok(plist) if verbose() => format!("{plist:?}"),
                Ok(plist) => match plist.as_dict() {
                    Some(fields) => {
                        let names = fields.keys().cloned().collect::<Vec<_>>().join(",");
                        format!("plist{{{names}}}")
                    }
                    None => "plist(not a dict)".to_string(),
                },
                Err(_) => printable(body),
            };
            println!(
                "{label:<34} {} {:<18} {:>5}B {summary}",
                response.status,
                response.reason,
                body.len()
            );
        }
        Err(error) => println!("{label:<34} ---- {error:#}"),
    }
}

/// A short, escaped look at a body that is not a plist.
fn printable(body: &[u8]) -> String {
    let text: String = body
        .iter()
        .take(64)
        .map(|byte| {
            if (0x20..0x7f).contains(byte) {
                *byte as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{text:?}")
}

/// One request on one fresh connection, skipped when a filter was given and
/// this row is not the one asked for.
fn probe(
    label: &str,
    filter: &str,
    host: &str,
    port: u16,
    send: impl FnOnce(&mut Control) -> anyhow::Result<aerosend::airplay::control::Response>,
) {
    if !filter.is_empty() && !label.contains(filter) {
        return;
    }
    let outcome = (|| -> anyhow::Result<aerosend::airplay::control::Response> {
        let mut control = Control::connect(host, port)?;
        control.read_deadline(DEADLINE)?;
        send(&mut control)
    })();
    describe(label, outcome);
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let addr = arguments
        .next()
        .unwrap_or_else(|| "192.168.0.37:40479".to_string());
    let filter = arguments.next().unwrap_or_default();
    let (host, port) = addr
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().expect("port")))
        .expect("host:port");
    println!("=== {host}:{port} filter={filter:?} ===");

    let ua_header = ("User-Agent", ua());
    let accept_plist = [("User-Agent", ua()), ("Accept", plist_ct())];
    let plist_headers = [("Content-Type", plist_ct()), ("User-Agent", ua())];
    let octet_headers = [("Content-Type", octet_ct()), ("User-Agent", ua())];

    // What the port speaks at all.
    probe("OPTIONS * rtsp", &filter, &host, port, {
        let headers = vec![ua_header.clone()];
        move |control| control.rtsp("OPTIONS", "*", &headers, &[])
    });
    probe("GET /info", &filter, &host, port, {
        let headers = accept_plist.to_vec();
        move |control| control.http("GET", "/info", &headers, &[])
    });

    // The endpoints every mirroring session asks about, with the bodies a real
    // handshake puts there: an empty request is a different question, and a
    // receiver that stubs the empty one can still answer the real one.
    probe("POST /pair-verify", &filter, &host, port, {
        let headers = octet_headers.to_vec();
        let body = aerosend::airplay::pairing::PairVerify::start().challenge();
        move |control| control.http("POST", "/pair-verify", &headers, &body)
    });
    probe("POST /fp-setup select", &filter, &host, port, {
        let headers = octet_headers.to_vec();
        let body = aerosend::airplay::fpsap::m1().unwrap_or_default();
        move |control| control.http("POST", "/fp-setup", &headers, &body)
    });

    // The mirroring dialects. `ekey`/`eiv` are left out because the question is
    // whether the receiver takes the shape of the request at all.
    let keys = Plist::dict()
        .set("isScreenMirroringSession", true)
        .set("statusFlags", 0i64)
        .to_bytes();
    probe("SETUP * keys rtsp", &filter, &host, port, {
        let headers = plist_headers.to_vec();
        let body = keys.clone();
        move |control| control.rtsp("SETUP", "*", &headers, &body)
    });
    probe("SETUP * keys http", &filter, &host, port, {
        let headers = plist_headers.to_vec();
        let body = keys.clone();
        move |control| control.http("POST", "/setup", &headers, &body)
    });
    let stream = Plist::dict()
        .set(
            "streams",
            Plist::Array(vec![Plist::dict()
                .set("type", 110i64)
                .set("streamConnectionID", 1234567i64)]),
        )
        .to_bytes();
    probe("SETUP * stream 110 rtsp", &filter, &host, port, {
        let headers = plist_headers.to_vec();
        let body = stream.clone();
        move |control| control.rtsp("SETUP", "*", &headers, &body)
    });

    // The AirTunes audio dialect, which is what a `_raop` service is normally
    // for; a receiver that answers this is a working audio endpoint even if it
    // has no mirror in it.
    probe("RECORD * rtsp", &filter, &host, port, {
        let headers = vec![ua_header.clone()];
        move |control| control.rtsp("RECORD", "*", &headers, &[])
    });
    probe("GET_PARAMETER * rtsp", &filter, &host, port, {
        let headers = vec![ua_header.clone()];
        move |control| control.rtsp("GET_PARAMETER", "*", &headers, &[])
    });
    probe("SETUP /audio rtsp", &filter, &host, port, {
        let headers = [
            ("User-Agent", ua()),
            (
                "Transport",
                "RTP/AVP/UDP;unicast;mode=record;control_port=6001;timing_port=6002".to_string(),
            ),
        ];
        move |control| control.rtsp("SETUP", "/audio", &headers, &[])
    });
    probe("ANNOUNCE /audio rtsp", &filter, &host, port, {
        let headers = [
            ("User-Agent", ua()),
            ("Content-Type", "application/sdp".to_string()),
        ];
        let body = b"v=0\r\no=- 0 0 IN IP4 0.0.0.0\r\ns=QuickTime\r\nt=0 0\r\na=range:npt=now-\r\nm=audio 0 RTP/AVP 108\r\na=rtpmap:108 ALAC/44100/2\r\n".to_vec();
        move |control| control.rtsp("ANNOUNCE", "/audio", &headers, &body)
    });
}
