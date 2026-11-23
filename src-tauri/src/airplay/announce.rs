//! The other AirPlay 1 media key: the one a receiver is handed in an SDP body.
//!
//! AirPlay 1 has two generations of putting a receiver in possession of the AES
//! key that seals the media. The FairPlay generation is an exchange — a
//! `fp-setup` certificate and a 72-byte `ekey` — and it only lands when the
//! receiver answers the select with one of the four factory certificates,
//! because only then do both sides run the same state machine over the key
//! message. The generation before it needs no exchange: the sender picks the
//! key, wraps it under the fixed AirPlay RSA public key and announces it as
//! `a=rsaaeskey`, with the IV beside it in the clear as `a=aesiv`. Every RAOP
//! receiver can unwrap that key because the matching private key is public
//! knowledge, shipped in the receiver rather than negotiated — see
//! `receiver::airplay::crypto`, which does exactly this unwrapping.
//!
//! A receiver of that line is recognised before the session starts, not after a
//! black screen: it answers `OPTIONS` with `ANNOUNCE` in its `Public:` list and
//! it refuses the FairPlay key message with a handshake error (`603`) instead of
//! an unknown-method error. For such a receiver the announced key is the only
//! key it can hold, so media sealed under anything else reads as noise.

use anyhow::{Context, Result, bail};

use crate::receiver::airplay::crypto::{RsaIdentity, base64_encode};

/// The key pair a session announces, and the `ANNOUNCE` body that carries it.
pub struct Announced {
    /// The AES key the media records are sealed under, chosen by the sender.
    pub aes_key: [u8; 16],
    /// Its IV, which travels in the clear beside the wrapped key.
    pub iv: [u8; 16],
    /// The SDP body, ready to post as `ANNOUNCE`.
    pub sdp: String,
}

/// Picks a session key and builds the body that hands it to the receiver.
///
/// `display` is what the receiver said it displays in its `/info` advert; the
/// geometry travels in the SDP because a receiver that configures a decoder
/// from the announcement has nothing else to size it with.
pub fn announce(display: Option<&crate::airplay::handshake::Display>) -> Result<Announced> {
    let aes_key: [u8; 16] = rand::random();
    let iv: [u8; 16] = rand::random();
    let identity = RsaIdentity::raop().context("the AirPlay RSA identity could not be loaded")?;
    let wrapped = identity
        .wrap_aes_key(&aes_key)
        .context("the session key could not be wrapped")?;
    if wrapped.len() != 256 {
        bail!(
            "the wrapped session key is {} bytes; this is not the 2048-bit AirPlay key",
            wrapped.len()
        );
    }
    let sdp = mirror_sdp(
        display.map(|d| d.width).unwrap_or(1920),
        display.map(|d| d.height).unwrap_or(1080),
        display.map(|d| d.max_fps).unwrap_or(30),
        &base64_encode(&wrapped),
        &base64_encode(&iv),
        crate::airplay::identity::current(),
    );
    Ok(Announced { aes_key, iv, sdp })
}

/// The `ANNOUNCE` body: a screen stream and the audio that rides with it, both
/// under the announced key.
///
/// The key attributes sit on the media lines rather than in the session
/// section because that is where the parsers in this line read them from, and
/// the payload type is repeated in `rtpmap`/`fmtp` for the same reason — a
/// receiver that matches an attribute to a stream by number finds nothing.
///
/// `reported` names the sender in the session lines. With `None` — the default,
/// and every receiver this product already works with — the body is exactly the
/// body this function wrote before; an identity only replaces the three lines
/// that describe who is announcing.
fn mirror_sdp(
    width: u32,
    height: u32,
    fps: u32,
    rsaaeskey: &str,
    aesiv: &str,
    reported: Option<&crate::airplay::identity::Identity>,
) -> String {
    let (origin, session, tool) = match reported {
        Some(identity) => (
            identity.origin.as_str(),
            identity.session.as_str(),
            format!("a=Tool: {}\r\n", identity.tool),
        ),
        None => (
            "AeroSend",
            "Screen Mirroring",
            "a=tool:AeroSend\r\n".to_string(),
        ),
    };
    format!(
        "v=0\r\n\
         o={origin} 0 0 IN IP4 0.0.0.0\r\n\
         s={session}\r\n\
         i={session}\r\n\
         c=IN IP4 0.0.0.0\r\n\
         t=0 0\r\n\
         {tool}\
         a=control:*\r\n\
         m=video 0 RTP/AVP 110\r\n\
         a=rtpmap:110 H264/90000\r\n\
         a=fmtp:110 packetization-mode=1;sprop-parameter-sets=,;profile-level-id=42001e\r\n\
         a=framerate:{fps}\r\n\
         a=framesize:110 {width}-{height}\r\n\
         a=rsaaeskey:{rsaaeskey}\r\n\
         a=aesiv:{aesiv}\r\n\
         m=audio 0 RTP/AVP 96\r\n\
         a=rtpmap:96 AppleLossless/44100/2\r\n\
         a=fmtp:96 44100 2 16 16 255 0 0 44100 2 1 0\r\n\
         a=rsaaeskey:{rsaaeskey}\r\n\
         a=aesiv:{aesiv}\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receiver::airplay::rtsp::Sdp;

    /// The receiver in this same binary reads the announcement: the wrapped key
    /// unwraps back to the one the sender picked and the IV arrives beside it.
    /// Without this, a black screen on a real receiver says nothing about which
    /// side of the wire the mistake is on.
    #[test]
    fn an_announced_key_is_readable_by_the_receiver_in_this_binary() {
        let announced = announce(Some(&crate::airplay::handshake::Display {
            width: 1920,
            height: 1080,
            max_fps: 30,
        }))
        .expect("announce");
        let sdp = Sdp::parse(&announced.sdp).expect("a RAOP receiver parses the body");
        let identity = RsaIdentity::raop().expect("the AirPlay identity");
        let key = identity
            .unwrap_aes_key(sdp.rsa_aes_key.as_ref().expect("rsaaeskey"))
            .expect("the wrapped key unwraps");
        assert_eq!(key, announced.aes_key.to_vec());
        assert_eq!(
            sdp.aes_iv.as_ref().expect("aesiv"),
            &announced.iv.to_vec()
        );
    }

    /// The geometry and the clock the receiver advertised reach it verbatim, and
    /// every media line carries the key beside it — a receiver that reads the
    /// announcement per stream finds one on each.
    fn mirror_sdp(
        width: u32,
        height: u32,
        fps: u32,
        rsaaeskey: &str,
        aesiv: &str,
    ) -> String {
        super::mirror_sdp(width, height, fps, rsaaeskey, aesiv, None)
    }

    #[test]
    fn the_announcement_names_the_display_the_receiver_asked_for() {
        let sdp = mirror_sdp(
            852,
            480,
            15,
            &base64_encode(&[0u8; 256]),
            &base64_encode(&[0u8; 16]),
        );
        assert!(sdp.contains("a=framesize:110 852-480"), "{sdp}");
        assert!(sdp.contains("a=framerate:15"), "{sdp}");
        assert!(sdp.contains("m=video 0 RTP/AVP 110"), "{sdp}");
        assert_eq!(
            sdp.lines()
                .filter(|line| line.contains("a=rsaaeskey:"))
                .count(),
            2,
            "{sdp}"
        );
    }

    /// The compatibility switch moves only the lines that say who is announcing.
    /// Every byte the receiver needs to decrypt and decode — the key attributes,
    /// the payload types, the geometry — is identical with and without it, which
    /// is what limits a failed identity cell to the identity.
    #[test]
    fn an_identity_replaces_only_the_lines_that_name_the_sender() {
        let key = base64_encode(&[7u8; 256]);
        let iv = base64_encode(&[3u8; 16]);
        let plain = mirror_sdp(1920, 1080, 30, &key, &iv);
        let apple = super::mirror_sdp(
            1920,
            1080,
            30,
            &key,
            &iv,
            Some(&crate::airplay::identity::Identity {
                user_agent: "AirPlay/620.8.2".to_string(),
                tool: "AirPlayX6.2".to_string(),
                origin: "iPhone".to_string(),
                session: "Public".to_string(),
                dacp_id: "E84F695E1D2E858C".to_string(),
                active_remote: "362498436".to_string(),
            }),
        );
        assert!(plain.starts_with("v=0\r\no=AeroSend 0 0 IN IP4 0.0.0.0\r\ns=Screen Mirroring"), "{plain}");
        assert!(plain.contains("a=tool:AeroSend"), "{plain}");
        assert!(apple.starts_with("v=0\r\no=iPhone 0 0 IN IP4 0.0.0.0\r\ns=Public"), "{apple}");
        assert!(apple.contains("a=Tool: AirPlayX6.2"), "{apple}");
        // the two bodies differ in exactly the three self-report lines
        let differing = plain
            .lines()
            .zip(apple.lines())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(differing, 4, "{plain}\n----\n{apple}");
        for line in ["a=rsaaeskey:", "a=aesiv:", "m=video", "m=audio", "a=framesize"] {
            assert_eq!(
                plain.lines().filter(|l| l.starts_with(line)).count(),
                apple.lines().filter(|l| l.starts_with(line)).count(),
                "{line}"
            );
        }
    }
}
