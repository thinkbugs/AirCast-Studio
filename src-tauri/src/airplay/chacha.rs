//! ChaCha20-Poly1305 — the cipher every HAP pairing message is sealed in.
//!
//! The pairing handshake never sends a key or a signature in the clear: M5 and
//! M6 of `pair-setup` and M2 and M3 of `pair-verify` are one-time authenticating
//! envelopes under a key derived from the session, and a receiver that cannot
//! open them answers with an error and the pairing is over.
//!
//! The nonce is the part most likely to be guessed wrong. HAP uses a 12-byte
//! nonce built as four zero bytes followed by eight ASCII label bytes
//! (`PS-Msg05`, `PS-Msg06`, `PV-Msg02`, `PV-Msg03`), so the label *is* the nonce
//! and the counter starts at zero for the Poly1305 key block.
//!
//! Poly1305 is computed over `GF(2^130 - 5)` with `num-bigint` rather than the
//! 32-bit-limb form, because the limb form's carry schedule is where this
//! algorithm is usually got wrong. The vectors below are from a reference
//! implementation, not from this file.

use anyhow::{bail, Result};
use num_bigint::BigUint;

const SIGMA: [u32; 4] = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];
/// `2^130 - 5`, the field Poly1305 accumulates in. It is 130 bits, so it is
/// seventeen bytes: `fb`, fifteen `ff`, `03`.
const POLY_PRIME: [u8; 17] = {
    let mut p = [0u8; 17];
    p[0] = 0xfb;
    let mut i = 1;
    while i < 16 {
        p[i] = 0xff;
        i += 1;
    }
    p[16] = 0x03;
    p
};

/// One ChaCha20 block: 64 bytes of keystream for `counter`.
pub fn block(key: &[u8; 32], nonce: &[u8; 12], counter: u32) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&SIGMA);
    for (i, word) in state[4..12].iter_mut().enumerate() {
        *word = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().expect("32-byte key"));
    }
    state[12] = counter;
    for (i, word) in state[13..16].iter_mut().enumerate() {
        *word = u32::from_le_bytes(nonce[4 * i..4 * i + 4].try_into().expect("12-byte nonce"));
    }

    let mut working = state;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for (i, word) in working.iter_mut().enumerate() {
        *word = word.wrapping_add(state[i]);
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// The keystream the payload is XORed against starts at block 1; block 0 holds
/// the Poly1305 key.
fn keystream(key: &[u8; 32], nonce: &[u8; 12], length: usize) -> Vec<u8> {
    let mut stream = Vec::with_capacity(length + 64);
    for counter in 1.. {
        stream.extend_from_slice(&block(key, nonce, counter));
        if stream.len() >= length {
            break;
        }
    }
    stream.truncate(length);
    stream
}

/// `r` is the first 16 bytes of the Poly1305 key, with the bits the algorithm
/// throws away cleared, and `s` the last 16.
///
/// The clamp is `r &= 0x0ffffffc0ffffffc0ffffffc0fffffff` read as a
/// little-endian number, which is not the same thing as clearing the top four
/// bits of every fourth byte: of each group of four, the fourth loses its top
/// four bits and the first — except in the lowest group, where that bitspace is
/// holding the number up — loses its bottom two.
fn poly_bits(digest_key: &[u8; 32]) -> (BigUint, BigUint) {
    let mut clamped = [0u8; 16];
    clamped.copy_from_slice(&digest_key[..16]);
    for (i, byte) in clamped.iter_mut().enumerate() {
        if i % 4 == 3 {
            *byte &= 15;
        } else if i % 4 == 0 && i > 0 {
            *byte &= 252;
        }
    }
    // A 17th zero byte keeps the top limbs of r inside the field.
    let mut clamped = clamped.to_vec();
    clamped.push(0);
    let r = BigUint::from_bytes_le(&clamped);
    (r, BigUint::from_bytes_le(&digest_key[16..]))
}

fn poly1305(digest_key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let prime = BigUint::from_bytes_le(&POLY_PRIME);
    let (r, s) = poly_bits(digest_key);
    let mut accumulator = BigUint::from(0u8);
    for chunk in message.chunks(16) {
        // Each block is the little-endian number it spells, plus the bit just
        // above its own length — a partial last block is not zero-padded, it is
        // shorter, and that difference is the whole padding scheme.
        let mut padded = chunk.to_vec();
        padded.push(1);
        accumulator = (accumulator + BigUint::from_bytes_le(&padded)) * &r;
        accumulator %= &prime;
    }
    let mask = (BigUint::from(1u8) << 128usize) - BigUint::from(1u8);
    let tag = (accumulator + s) & mask;
    let mut out = [0u8; 16];
    let bytes = tag.to_bytes_le();
    out[..bytes.len()].copy_from_slice(&bytes);
    out
}

/// The AAD is authenticated but never encrypted, and both lengths are hashed in
/// so that swapping them cannot produce a valid tag.
fn mac_input(aad: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let mut input = aad.to_vec();
    input.extend(std::iter::repeat_n(0, (16 - aad.len() % 16) % 16));
    input.extend_from_slice(ciphertext);
    input.extend(std::iter::repeat_n(0, (16 - ciphertext.len() % 16) % 16));
    input.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    input.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());
    input
}

/// Encrypt and tag: the ciphertext with the 16-byte tag appended, as the
/// handshake writes it into a TLV value.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let digest_key = block(key, nonce, 0);
    let stream = keystream(key, nonce, plaintext.len());
    let ciphertext: Vec<u8> = plaintext
        .iter()
        .zip(stream)
        .map(|(byte, mask)| byte ^ mask)
        .collect();
    let mut sealed = ciphertext.clone();
    sealed.extend_from_slice(&poly1305(
        &digest_key[..32].try_into().expect("32-byte key"),
        &mac_input(aad, &ciphertext),
    ));
    sealed
}

/// Open a sealed message, refusing anything whose tag does not match.
pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < 16 {
        bail!(
            "a sealed pairing message needs a 16-byte tag, this one is {} bytes",
            sealed.len()
        );
    }
    let (ciphertext, tag) = sealed.split_at(sealed.len() - 16);
    let digest_key = block(key, nonce, 0);
    let expected = poly1305(
        &digest_key[..32].try_into().expect("32-byte key"),
        &mac_input(aad, ciphertext),
    );
    // Compare without stopping at the first difference, so the time an attempt
    // takes cannot say how much of the tag was already right.
    let difference = tag
        .iter()
        .zip(expected)
        .fold(0u8, |seen, (byte, wanted)| seen | (byte ^ wanted));
    if difference != 0 {
        bail!("the tag on this pairing message does not match, so it is not from the receiver");
    }
    let stream = keystream(key, nonce, ciphertext.len());
    Ok(ciphertext
        .iter()
        .zip(stream)
        .map(|(byte, mask)| byte ^ mask)
        .collect())
}

/// Seal with the handshake's nonce: four zero bytes then an eight-byte label.
pub fn seal_labelled(key: &[u8; 32], label: &[u8; 8], plaintext: &[u8]) -> Vec<u8> {
    seal(key, &nonce_label(label), &[], plaintext)
}

/// Open with the handshake's nonce.
pub fn open_labelled(key: &[u8; 32], label: &[u8; 8], sealed: &[u8]) -> Result<Vec<u8>> {
    open(key, &nonce_label(label), &[], sealed)
}

fn nonce_label(label: &[u8; 8]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;

fn bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const BLOCK_ZERO: &str = "50aa14727114978c18387a4236d35dd0374c6e37b13b900f288c9c90e0d471e4\
                              55692a6e0ab4b93972193c315eb1c4d2293609f9b47a74ace30c65624c0d31c7";
    const BLOCK_ONE: &str = "a0b3bd45b783efb265fb2d5987d12b504e9c109eb9b932efe36d2469c495a348";
    const LABEL_SEALED: &str = "649beb1f44fa4854dd49a5013727938862afa6f0d5c1bc4562c03fa7db9e976c\
                                05ade3";
    const EMPTY_SEALED: &str = "82c763e794419b1ca69a6fa910cb3710";
    const AAD_SEALED: &str = "a0b3bd45f9fc918e0c379ab99beb907ef2017abb";
    const LONG_SEALED: &str = "10a3f5f31094130660d46c5d93c6e75fc50b946a3e47161c34f208f44e69276c\
                               111dd830409937a1867e20ae56fb10fd45e59529a3dfb3bf774932a9afcf9b32\
                               b34ee73a0a8e7469b09f8fe0266f0711ce3a577a6443472ee8a91b39591a63fd\
                               a646cf7b873c73755f1fddcd46ac15c732e6a119c1eae283696307b2761d76dc\
                               a7e96a9ae5657ea9ffd97265f1335da008deb3963c6ee51d2b49cdb255922c42\
                               280579a8aad4b7bc148a4dd364fd26e25ab9fc79cfb1b7a28f1305929b9fece5\
                               9cb69e20d350f2f643e5a4ecbf0487f96564d4f3453fb176";

    fn key() -> [u8; 32] {
        bytes(KEY).try_into().unwrap()
    }

    /// The block function on its own, so a wrong quarter-round is not hidden
    /// inside a keystream that then fails for a different reason.
    #[test]
    fn the_block_function_matches_the_reference_stream() {
        assert_eq!(
            block(&key(), &nonce_label(b"PS-Msg05"), 0).to_vec(),
            bytes(BLOCK_ZERO)
        );
        // The reference tool only exposes ChaCha20 as a cipher, so the second
        // vector is the keystream with bytes 0..32 masked back over it.
        let masked = bytes(BLOCK_ONE);
        let stream = block(&key(), &nonce_label(b"PV-Msg02"), 1);
        assert_eq!(
            stream[..32]
                .iter()
                .zip(0u8..)
                .map(|(byte, i)| byte ^ i)
                .collect::<Vec<_>>(),
            masked
        );
    }

    /// Every pairing envelope uses a label as its nonce, so the same key sealed
    /// under two labels has to give two different messages.
    #[test]
    fn a_label_is_the_nonce() {
        let payload = b"Pair-Verify-Encrypt".to_vec();
        assert_eq!(
            seal_labelled(&key(), b"PS-Msg05", &payload),
            bytes(LABEL_SEALED)
        );
        assert_ne!(
            seal_labelled(&key(), b"PS-Msg06", &payload),
            bytes(LABEL_SEALED)
        );
    }

    /// No payload is not no message: the tag still goes out.
    #[test]
    fn an_empty_payload_still_carries_a_tag() {
        assert_eq!(seal_labelled(&key(), b"PV-Msg03", &[]), bytes(EMPTY_SEALED));
        assert_eq!(open_labelled(&key(), b"PV-Msg03", &bytes(EMPTY_SEALED)).unwrap(), Vec::<u8>::new());
    }

    /// The `HAPSession` block framing authenticates the two length bytes as AAD
    /// without encrypting them, which is the one case the mirroring path needs.
    #[test]
    fn additional_data_is_authenticated_but_not_encrypted() {
        let sealed = seal(&key(), &nonce_label(b"PV-Msg02"), &[0x0a, 0x0b], &[0, 1, 2, 3]);
        assert_eq!(sealed, bytes(AAD_SEALED));
        assert_eq!(
            open(&key(), &nonce_label(b"PV-Msg02"), &[0x0a, 0x0b], &sealed).unwrap(),
            vec![0, 1, 2, 3]
        );
        assert!(
            open(&key(), &nonce_label(b"PV-Msg02"), &[0x0a, 0x0c], &sealed).is_err(),
            "a changed AAD must not open"
        );
    }

    /// 200 bytes runs past three keystream blocks, and the last partial block is
    /// where a counter or a truncate mistake shows up.
    #[test]
    fn a_payload_spanning_several_blocks() {
        let plaintext: Vec<u8> = (0..200u8).collect();
        let sealed = seal_labelled(&key(), b"PS-Msg06", &plaintext);
        assert_eq!(sealed, bytes(LONG_SEALED));
        assert_eq!(open_labelled(&key(), b"PS-Msg06", &sealed).unwrap(), plaintext);
    }

    /// A tag is checked, not trusted: this is the only thing standing between a
    /// man in the middle and a pairing that completes.
    #[test]
    fn a_tampered_message_is_refused() {
        let mut sealed = bytes(LONG_SEALED);
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        let error = open_labelled(&key(), b"PS-Msg06", &sealed)
            .expect_err("one flipped tag byte must not open");
        assert!(error.to_string().contains("tag"), "{error}");

        // A truncated envelope cannot even have a tag to read.
        assert!(open_labelled(&key(), b"PS-Msg06", &sealed[..8]).is_err());
    }

    /// The clamp is the difference between Poly1305 and a broken MAC: of every
    /// four little-endian bytes the fourth keeps four bits and, from the second
    /// group onwards, the first keeps six, which is what holds `r` below
    /// 2^130-5. The lowest byte keeps all eight, and a clamp that trims it too
    /// changes the tag of every message.
    #[test]
    fn the_multiplier_is_clamped_to_the_field() {
        let (r, s) = poly_bits(&[0xffu8; 32]);
        assert_eq!(
            r.to_bytes_le(),
            vec![0xff, 0xff, 0xff, 0x0f, 0xfc, 0xff, 0xff, 0x0f,
                 0xfc, 0xff, 0xff, 0x0f, 0xfc, 0xff, 0xff, 0x0f]
        );
        assert_eq!(s.to_bytes_le(), vec![0xffu8; 16]);
        let prime = BigUint::from_bytes_le(&POLY_PRIME);
        assert!(r < prime);
    }
}
