//! Which key does a receiver actually sign its pair-verify reply with?
//!
//! ```text
//! cargo run --release --example pairing_probe -- 192.168.0.37:52244
//! cargo run --release --example pairing_probe -- 192.168.0.37:52244 wide
//! ```
//!
//! The product path verifies against exactly one candidate — the `pk` from
//! `GET /info`, or, when that is not a usable key, the body of `POST
//! /pair-setup` — and a "does not verify" read off a single candidate says as
//! much about the candidate as about the signature. This probe collects every
//! identity the receiver hands out on one connection, runs one exchange, and
//! then tries all of them, printing the decrypted signature underneath so the
//! reader can see what was being checked.
//!
//! Two sequences, because the order of the questions is itself a variable: the
//! default is the sender's own (`/info`, then pair-verify) so the verdict
//! transfers to a session; `wide` asks `/pair-setup` in between, which is the
//! only way to learn whether that endpoint holds the signing key — and on a
//! receiver that poisons its socket behind a method it does not implement, it is
//! also the way to lose the exchange, which is why it is the opt-in and not the
//! default.
//!
//! Nothing here is a session: no SETUP, no media, no TEARDOWN. One control
//! connection and one exchange.

use anyhow::{bail, Context, Result};
use aerosend::airplay::aes::AesCtr;
use aerosend::airplay::control::Control;
use aerosend::airplay::pairing::PairVerify;
use aerosend::airplay::plist::Plist;
use sha2::{Digest, Sha512};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The candidate keys, each named by the question that produced it, so a verdict
/// can be read as "which endpoint to ask" rather than "some key works".
#[derive(Clone)]
struct Candidate {
    where_from: String,
    key: [u8; 32],
}

fn label_hash(label: &str, shared: &[u8]) -> [u8; 16] {
    let digest = Sha512::new()
        .chain_update(label)
        .chain_update(shared)
        .finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let addr = arguments
        .next()
        .unwrap_or_else(|| "192.168.0.37:52244".to_string());
    let wide = arguments.next().is_some_and(|mode| mode == "wide");
    let Some((host, port)) = addr.rsplit_once(':').map(|(h, p)| (h.to_string(), p.parse::<u16>().expect("port"))) else {
        eprintln!("want host:port");
        std::process::exit(2);
    };
    if let Err(error) = run(&host, port, wide) {
        eprintln!("probe failed: {error:#}");
        std::process::exit(1);
    }
}

fn run(host: &str, port: u16, wide: bool) -> Result<()> {
    let mut control = Control::connect(host, port)?;
    let mut candidates: Vec<Candidate> = Vec::new();

    // `/info` in both framings: a receiver with two stacks behind one port can
    // answer them from different places, and then the advertised key depends on
    // how the question was spelled.
    for framing in ["HTTP", "RTSP"] {
        let response = if framing == "HTTP" {
            control.http(
                "GET",
                "/info",
                &[
                    ("Accept", "application/x-apple-binary-plist".to_string()),
                    ("User-Agent", "AirPlay/320.20".to_string()),
                ],
                &[],
            )
        } else {
            control.rtsp(
                "GET",
                "/info",
                &[
                    ("Accept", "application/x-apple-binary-plist".to_string()),
                    ("User-Agent", "AirPlay/320.20".to_string()),
                ],
                &[],
            )
        };
        match response {
            Ok(response) => {
                let summary = match response.plist(&format!("GET /info {framing}")) {
                    Ok(plist) => {
                        let advertised = plist.get("pk");
                        let described = match advertised {
                            None => "no `pk`".to_string(),
                            Some(field) => describe(field),
                        };
                        if let Some(key) = advertised.and_then(Plist::as_data).and_then(read_key) {
                            candidates.push(Candidate {
                                where_from: format!("GET /info {framing}"),
                                key,
                            });
                        }
                        format!(
                            "model={} srcvers={} pk: {described}",
                            plist
                                .get("model")
                                .and_then(Plist::as_str)
                                .unwrap_or("?"),
                            plist
                                .get("sourceVersion")
                                .and_then(Plist::as_str)
                                .unwrap_or("?"),
                        )
                    }
                    Err(error) => format!("body is not the advert we read: {error}"),
                };
                println!(
                    "GET /info {framing}: {} {} ({} B) | {summary}",
                    response.status,
                    response.reason,
                    response.body.len()
                );
            }
            Err(error) => println!("GET /info {framing}: ERROR {error:#}"),
        }
    }

    if wide {
        // Three spellings of the same question, because 8.4.32 answers an empty
        // POST with 600 Request Body Size Error: whether a body makes it hand
        // over an identity is the difference between a second candidate and none.
        for (name, body) in [
            ("empty", Vec::new()),
            ("state-only", vec![1u8, 0]),
            ("method 6", vec![6, 1, 1, 0]),
        ] {
            let result = control.http(
                "POST",
                "/pair-setup",
                &[
                    ("Content-Type", "application/octet-stream".to_string()),
                    ("User-Agent", "AirPlay/320.20".to_string()),
                ],
                &body,
            );
            match result {
                Ok(response) => {
                    println!(
                        "POST /pair-setup {name}: {} {} ({} B) | {}",
                        response.status,
                        response.reason,
                        response.body.len(),
                        if response.body.len() <= 96 {
                            hex(&response.body)
                        } else {
                            format!("{}…", hex(&response.body[..96]))
                        }
                    );
                    if let Some(key) = read_key(&response.body) {
                        candidates.push(Candidate {
                            where_from: format!("POST /pair-setup {name}"),
                            key,
                        });
                    }
                }
                Err(error) => println!("POST /pair-setup {name}: ERROR {error:#}"),
            }
        }
    }

    let mut verify = PairVerify::start();
    let m1 = verify.challenge();
    println!(
        "our pair-verify keys: x25519 {} ed25519 {}",
        hex(&m1[4..36]),
        hex(&m1[36..68])
    );
    let reply = match control.http(
        "POST",
        "/pair-verify",
        &[
            ("Content-Type", "application/octet-stream".to_string()),
            ("User-Agent", "AirPlay/320.20".to_string()),
        ],
        &m1,
    ) {
        Ok(response) => {
            println!(
                "POST /pair-verify (M1): {} {} ({} B)",
                response.status,
                response.reason,
                response.body.len()
            );
            response
        }
        Err(error) => bail!("pair-verify did not answer: {error:#}"),
    };
    if reply.body.len() < 96 {
        println!("  a {} B body is not a pair-verify reply; nothing to check", reply.body.len());
        return Ok(());
    }
    println!("  their x25519: {}", hex(&reply.body[..32]));

    if candidates.is_empty() {
        println!("no candidate key was offered on this connection; the probe cannot name a signer");
    }
    for candidate in &candidates {
        let verdict = match verify.finish(&reply.body, &candidate.key) {
            Ok(_) => "VERIFIES the signature",
            Err(_) => "does not verify",
        };
        println!(
            "  {} {}: {verdict}",
            candidate.where_from,
            hex(&candidate.key)
        );
    }

    // The bytes the signature check was run over. `finish` sets the shared
    // secret before it checks the peer, so the keystream is available even when
    // every candidate above failed — which is the point: it shows whether the
    // reply carries a signature at all.
    let shared = verify
        .shared_secret()
        .context("the exchange produced no shared secret")?;
    let key = label_hash("Pair-Verify-AES-Key", &shared);
    let iv = label_hash("Pair-Verify-AES-IV", &shared);
    let mut cipher = AesCtr::new(&key, &iv)?;
    let signature = cipher.process(&reply.body[32..96]);
    println!("  decrypted signature: {}", hex(&signature));
    if signature.iter().all(|byte| *byte == 0) {
        println!("  which is 64 zero bytes: a stub, not a signature");
    }
    let ours = &m1[4..36];
    if signature == [reply.body[..32].to_vec(), ours.to_vec()].concat() {
        println!("  which is the two x25519 keys copied back: an echo of our own request");
    }
    Ok(())
}

fn describe(field: &Plist) -> String {
    if let Some(bytes) = field.as_data() {
        return format!("{} bytes {}", bytes.len(), hex(&bytes[..bytes.len().min(32)]));
    }
    if let Some(text) = field.as_str() {
        return format!("text of {} characters: {text}", text.len());
    }
    "a field that is neither data nor text".to_string()
}

fn read_key(bytes: &[u8]) -> Option<[u8; 32]> {
    if bytes.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(bytes);
    Some(key)
}
