//! TLV8 — the framing every pairing message is written in.
//!
//! One byte of type, one byte of length, then that many bytes of value. A value
//! longer than 255 bytes is continued by a second entry with the same type,
//! which is what the pairing spec asks for and what a receiver accepts: the
//! 384-byte SRP public key in a `pair-setup` reply is the one value in the
//! handshake that does not fit in a byte.
//!
//! A length byte of `0xFF` is not a marker for a longer length: it is a full
//! 255-byte chunk, and the byte after it is the first byte of the value. Reading
//! it as a header would shift every pairing reply by two bytes, so only the
//! spec's spelling is read — and written.

use anyhow::{bail, Result};

pub const METHOD: u8 = 0x00;
pub const IDENTIFIER: u8 = 0x01;
pub const SALT: u8 = 0x02;
pub const PUBLIC_KEY: u8 = 0x03;
pub const PROOF: u8 = 0x04;
pub const ENCRYPTED_DATA: u8 = 0x05;
pub const SEQUENCE: u8 = 0x06;
pub const ERROR: u8 = 0x07;
pub const BACK_OFF: u8 = 0x08;
pub const SIGNATURE: u8 = 0x0A;
pub const NAME: u8 = 0x11;
pub const FLAGS: u8 = 0x13;

/// The longest value a single entry can count; anything more is continued.
const MAX_CHUNK: usize = 255;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tlv8 {
    entries: Vec<(u8, Vec<u8>)>,
}

impl Tlv8 {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a value, split across continuations when one byte cannot count it.
    pub fn add(&mut self, kind: u8, value: &[u8]) -> &mut Self {
        let mut rest = value;
        loop {
            let take = rest.len().min(MAX_CHUNK);
            self.entries.push((kind, rest[..take].to_vec()));
            rest = &rest[take..];
            if rest.is_empty() {
                return self;
            }
        }
    }

    pub fn encoded(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, value) in &self.entries {
            out.push(*kind);
            out.push(value.len() as u8);
            out.extend_from_slice(value);
        }
        out
    }

    /// Read a body, joining the continuations of a long value back into one.
    ///
    /// Consecutive entries of the same type are merged without asking, because
    /// a split value and two accidental values of one type are indistinguishable
    /// on the wire — and the handshake only ever carries one of each.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut entries: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut at = 0usize;
        while at < bytes.len() {
            if at + 2 > bytes.len() {
                bail!("TLV8 ends mid-header with {} byte(s) left", bytes.len() - at);
            }
            let kind = bytes[at];
            let len = bytes[at + 1] as usize;
            let value_at = at + 2;
            if value_at + len > bytes.len() {
                bail!(
                    "TLV8 type {kind:#04x} claims {len} bytes with only {} available",
                    bytes.len() - value_at
                );
            }
            match entries.last_mut() {
                Some((last, body)) if *last == kind => body.extend_from_slice(&bytes[value_at..value_at + len]),
                _ => entries.push((kind, bytes[value_at..value_at + len].to_vec())),
            }
            at = value_at + len;
        }
        Ok(Self { entries })
    }

    pub fn value(&self, kind: u8) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.as_slice())
    }

    /// The single-byte sequence number, which is how every step of the
    /// handshake knows where it is.
    pub fn sequence(&self) -> Option<u8> {
        self.value(SEQUENCE).filter(|v| v.len() == 1).map(|v| v[0])
    }

    pub fn error(&self) -> Option<u8> {
        self.value(ERROR).filter(|v| v.len() == 1).map(|v| v[0])
    }

    pub fn kinds(&self) -> impl Iterator<Item = u8> + '_ {
        self.entries.iter().map(|(k, _)| *k)
    }
}

/// The named error values a pairing refusal carries, from the HAP specification.
/// An unknown code still has to be reported, so this is what the message says
/// *in addition* to the number.
pub fn error_name(code: u8) -> &'static str {
    match code {
        0x01 => "the request could not be completed",
        0x02 => "the pairing code is wrong",
        0x03 => "too many attempts, wait for the back-off",
        0x04 => "this receiver has no pairing slots left",
        0x05 => "this receiver has refused too many tries",
        0x06 => "the receiver is not accepting pairings right now",
        0x07 => "the receiver is busy pairing something else",
        _ => "refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason the continuation rule exists, and the shape of the reply a
    /// live iMac gives: sequence, salt, and a public key too long for one byte.
    #[test]
    fn a_long_value_is_split_and_reads_back_whole() {
        let key: Vec<u8> = (0..384).map(|i| (i % 251) as u8).collect();
        let body = Tlv8::new()
            .add(SEQUENCE, &[2])
            .add(SALT, &[0x5au8; 16])
            .add(PUBLIC_KEY, &key)
            .encoded();
        // 1 + 1 + 1 for the sequence, 1 + 1 + 16 for the salt, and the key in a
        // 255-byte chunk plus a 129-byte tail.
        assert_eq!(body.len(), 3 + 18 + (2 + 255) + (2 + 129));
        let read = Tlv8::decode(&body).expect("the split body decodes");
        assert_eq!(read.sequence(), Some(2));
        assert_eq!(read.value(SALT), Some(&[0x5au8; 16][..]));
        assert_eq!(read.value(PUBLIC_KEY), Some(&key[..]), "the two chunks join back");
    }

    /// A length byte of `0xFF` counts a full chunk, and the two bytes after it
    /// belong to the value. A `pair-setup` reply whose 384-byte key begins with
    /// those two bytes is the case that has to read back whole.
    #[test]
    fn a_full_chunk_is_not_a_long_length_header() {
        let mut body = vec![SALT, 16];
        body.extend((0..16u8).map(|i| i + 1));
        body.push(PUBLIC_KEY);
        body.push(0xFF);
        body.extend((0..255u16).map(|i| (i * 7) as u8));
        body.extend([PUBLIC_KEY, 129]);
        body.extend((0..129u16).map(|i| (i * 11) as u8));
        let read = Tlv8::decode(&body).expect("the two chunks join");
        assert_eq!(read.value(PUBLIC_KEY).map(<[u8]>::len), Some(384));
        assert_eq!(read.value(SALT).map(<[u8]>::len), Some(16));
    }

    #[test]
    fn a_truncated_value_is_an_error_not_a_panic() {
        // One entry claiming 200 bytes with 3 on the wire.
        let error = Tlv8::decode(&[PUBLIC_KEY, 200, 1, 2, 3])
            .expect_err("a body shorter than its own length must be refused");
        assert!(error.to_string().contains("claims 200"), "{error}");
        assert!(Tlv8::decode(&[SEQUENCE]).expect_err("a header needs two bytes").to_string().contains("mid-header"));
        // An empty body is not an error: it is what a receiver answers
        // /pair-pin-start with.
        assert_eq!(Tlv8::decode(&[]).unwrap(), Tlv8::new());
    }

    #[test]
    fn a_refusal_names_both_the_code_and_the_wait() {
        let body = Tlv8::new().add(ERROR, &[2]).add(BACK_OFF, &[4]).add(SEQUENCE, &[1]).encoded();
        let read = Tlv8::decode(&body).unwrap();
        assert_eq!(read.error(), Some(2));
        assert_eq!(read.sequence(), Some(1));
        assert_eq!(error_name(2), "the pairing code is wrong");
        assert_eq!(error_name(0x7f), "refused", "an unknown code still says something");
    }

    /// An empty value keeps its type: a sender that drops it would move every
    /// later field in the reply.
    #[test]
    fn an_empty_value_is_still_an_entry() {
        let body = Tlv8::new().add(METHOD, &[]).add(SEQUENCE, &[1]).encoded();
        let read = Tlv8::decode(&body).unwrap();
        assert_eq!(read.value(METHOD), Some(&[][..]));
        assert_eq!(read.kinds().collect::<Vec<_>>(), vec![METHOD, SEQUENCE]);
    }
}
