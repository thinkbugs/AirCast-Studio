//! FairPlay SAP — the sender authentication handshake AirPlay 2 receivers
//! require before they will open a session.
//!
//! It is four `POST /fp-setup` messages:
//!
//! ```text
//! M1  16 bytes   FPLY 03 01 01 00, body length 4, marker, flags, capability, 0xbb
//! M2 142 bytes   FPLY 03 01 02 00, body length 0x82, marker, mode, 128-byte challenge
//! M3 164 bytes   FPLY 03 01 03 00, the sender's answer plus its local SAP
//! M4  32 bytes   acknowledgement; a refusal is 403 with no body
//! ```
//!
//! M1 announces the sender, M2 proves the receiver is real, M3 is the answer
//! computed from the challenge, and a correct M3 is what unblocks the session.
//!
//! The computation between M2 and M3 is a whitebox construction — an 840-step
//! ring hash feeding a byte circuit, not a named primitive — and its reference
//! implementation is LGPL-3.0. Rather than link that into this product it runs
//! as a separate helper process (`resources/fpsap/fairplay-helper.exe`) that
//! speaks base64 on stdin/stdout; the license and source pointer ship next to
//! the binary in `resources/fpsap/NOTICE.txt`. This module is only the process
//! boundary: no part of the algorithm lives here.

use anyhow::{bail, Context, Result};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

/// The helper is a console program and AeroSend is not, so a bare spawn gives it
/// its own terminal window — two per `fp-setup`, and an `fp-setup` runs for the
/// dialect probe as well as for the session. `FfmpegCommand` hides its own
/// children (see `capture::encoder`); this is the other process we spawn.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// M1, the fixed opener.
pub fn m1() -> Result<Vec<u8>> {
    run("m1", None)
}

/// M3, computed from the receiver's 142-byte M2.
pub fn m3(challenge: &[u8]) -> Result<Vec<u8>> {
    run("m3", Some(challenge))
}

fn run(command: &str, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let helper = helper_path()?;
    let mut process = Command::new(&helper);
    #[cfg(windows)]
    process.creation_flags(CREATE_NO_WINDOW);
    process.arg(command);
    if let Some(input) = input {
        process.arg(base64_encode(input));
    }
    let output = process
        .output()
        .with_context(|| format!("running {}", helper.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("FairPlay helper failed: {}", stderr.trim());
    }
    let encoded = String::from_utf8(output.stdout).context("FairPlay helper output is not UTF-8")?;
    base64_decode(encoded.trim()).context("FairPlay helper output is not base64")
}

/// The helper next to the executable, then the development tree. The
/// environment variable exists so a packaged build can point somewhere else
/// without a rebuild.
fn helper_path() -> Result<PathBuf> {
    const NAME: &str = if cfg!(windows) {
        "fairplay-helper.exe"
    } else {
        "fairplay-helper"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("AEROSEND_FPSAP_HELPER") {
        candidates.push(PathBuf::from(explicit));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("fpsap").join(NAME));
            candidates.push(dir.join(NAME));
            candidates.push(dir.join("resources").join("fpsap").join(NAME));
            // macOS bundle: Contents/MacOS/<exe> next to Contents/Resources/…
            if let Some(contents) = dir.parent() {
                candidates.push(contents.join("Resources").join("fpsap").join(NAME));
                candidates.push(contents.join("Resources").join(NAME));
            }
        }
    }
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        candidates.push(
            PathBuf::from(manifest)
                .join("resources")
                .join("fpsap")
                .join(NAME),
        );
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| anyhow::anyhow!("the FairPlay helper ({NAME}) is missing from the install"))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let value = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(ALPHABET[(value >> 18 & 0x3f) as usize] as char);
        out.push(ALPHABET[(value >> 12 & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(value >> 6 & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(value & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            other if other.is_ascii_whitespace() => continue,
            other => bail!("invalid base64 byte {other:#04x}"),
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_every_padding_case() {
        for length in 0..8 {
            let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&bytes)).unwrap(), bytes);
        }
        assert_eq!(base64_encode(b"M1"), "TTE=");
        assert_eq!(base64_decode("RlBMWQMBAQAAAAAEAgADuw==").unwrap(), m1_bytes());
    }

    fn m1_bytes() -> Vec<u8> {
        (0..32)
            .step_by(2)
            .map(|i| u8::from_str_radix(&"46504c590301010000000004020003bb"[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The opener is fixed by the protocol; a helper that produces anything
    /// else is the wrong build.
    #[test]
    fn the_opener_is_the_standard_m1() {
        let Ok(opener) = m1() else {
            eprintln!("FairPlay helper not present; skipping the wire check");
            return;
        };
        assert_eq!(opener, m1_bytes(), "M1 moved");
        assert_eq!(opener.len(), 16);
        assert_eq!(&opener[..4], b"FPLY");
    }
}
