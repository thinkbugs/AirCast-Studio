//! HMAC-SHA512 and HKDF-SHA512 — the two steps a pairing label becomes a key.
//!
//! Every key in the handshake comes out of `HKDF(salt = <label>, info = <label>)`
//! over a shared secret, so a mistake here is a keystream nobody can read. The
//! vectors below were produced by two implementations that are not this one
//! (Python's standard-library `hmac` and OpenSSL through `cryptography`), which
//! is the only kind of check that catches an off-by-one in the key padding.

use sha2::{Digest, Sha512};

/// SHA-512's block size, which is what a key longer than this gets hashed down
/// from, and a shorter one gets padded out to.
const BLOCK: usize = 128;
const DIGEST: usize = 64;

pub fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; DIGEST] {
    let hashed = Sha512::digest(key);
    let base: &[u8] = if key.len() > BLOCK { &hashed } else { key };

    let mut block = [0u8; BLOCK];
    block[..base.len()].copy_from_slice(base);

    let mut inner_key = block;
    for byte in &mut inner_key {
        *byte ^= 0x36;
    }
    let mut inner = Sha512::new();
    inner.update(inner_key);
    inner.update(data);
    let inner = inner.finalize();

    let mut outer_key = block;
    for byte in &mut outer_key {
        *byte ^= 0x5c;
    }
    let mut outer = Sha512::new();
    outer.update(outer_key);
    outer.update(inner);
    outer.finalize().into()
}

/// HKDF (RFC 5869) with SHA-512, extract then expand.
///
/// An empty salt is the zero-filled salt, not the empty key: the two are
/// different HMAC inputs and the difference shows up as a key that decrypts
/// into garbage.
pub fn hkdf_sha512(salt: &[u8], ikm: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    let zeros = [0u8; DIGEST];
    let prk = hmac_sha512(if salt.is_empty() { &zeros } else { salt }, ikm);

    let mut out = Vec::with_capacity(length);
    let mut previous: &[u8] = &[];
    let mut counter = 1u8;
    while out.len() < length {
        let mut input = previous.to_vec();
        input.extend_from_slice(info);
        input.push(counter);
        let block = hmac_sha512(&prk, &input);
        out.extend_from_slice(&block);
        previous = &out[out.len() - DIGEST..];
        counter += 1;
    }
    out.truncate(length);
    out
}

/// The shape every pairing label is used in: 32 bytes out of a named salt and
/// info over a shared secret.
pub fn derive_key(salt: &str, info: &str, ikm: &[u8]) -> [u8; 32] {
    hkdf_sha512(salt.as_bytes(), ikm, info.as_bytes(), 32)
        .try_into()
        .expect("32 bytes asked for")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn unhex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hmac_matches_two_other_implementations() {
        assert_eq!(
            unhex(&hmac_sha512(b"key", b"The quick brown fox jumps over the lazy dog")),
            concat!(
                "b42af09057bac1e2d41708e48a902e09b5ff7f12ab428a4fe86653c73dd248fb",
                "82f948a549f7b791a5b41915ee4d1ec3935357e4e2317250d0372afa2ebeeb3a",
            )
        );
        assert_eq!(
            unhex(&hmac_sha512(b"Jefe", b"what am I doing")),
            concat!(
                "90a279f1e6c5ec5489c4749a73daab9d33bc507e09b65f8d39df167cf3d5189b",
                "70bbce9ef19f5497f07d8d21ec34efc4fca82e00aaf76362970c7e11ea8ff970",
            )
        );
        let key: Vec<u8> = (0..32).collect();
        assert_eq!(
            unhex(&hmac_sha512(&key, b"")),
            concat!(
                "b04a70f45e9529968060f0026344d5f4da59f1c3ce228245f6bb088d7b8aa9fc",
                "8f5f3c2a48027e48338de0fbec7d9d8fed963ae333d2b9c5704e2e95864ec78b",
            ),
            "an empty message still has a MAC"
        );

        // The branch where the key is hashed before being padded.
        let long: Vec<u8> = (0..160).collect();
        assert_eq!(
            unhex(&hmac_sha512(&long, b"over the block size, so the key is hashed first")),
            concat!(
                "7e73a2ff113d2caf90fce9ff7037efef3bb0349be877415f8311adc07fe35d1e",
                "b06c12334e85e5ad923c613963a7339ad4cf69fe3188581eeef0fddda9bb099b",
            )
        );
    }

    #[test]
    fn hkdf_matches_the_labels_the_handshake_uses() {
        let key: Vec<u8> = (0..32).collect();
        assert_eq!(
            unhex(&hkdf_sha512(b"Pair-Setup-Encrypt-Salt", &key, b"Pair-Setup-Encrypt-Info", 32)),
            "52890146745a52e57b82b859a7a3679c7f3d40bb295b055a0c8fa8af92a3746d",
            "the label pair that encrypts the identity in M5"
        );
        assert_eq!(
            unhex(&hkdf_sha512(
                b"Pair-Verify-Encrypt-Salt",
                &[0x5au8; 32],
                b"Pair-Verify-Encrypt-Info",
                32
            )),
            "106adbb339cebf693cbfb9bb115a7570130f0accacc04f19482e11614e59fb75"
        );
        assert_eq!(
            unhex(&hkdf_sha512(b"salt", b"ikm", b"info", 64)),
            concat!(
                "f8666bd3fdd88840c947614272dd065c71c541b0de03ff738644dffc3facec64",
                "6317f3819f453c7f0c4b4fb70680b07f020c3e26ce190895b104a4f8d4770f07",
            )
        );

        // More than one digest: the chaining of blocks has to carry the previous
        // block in, and the trailing partial block has to be cut.
        let ikm: Vec<u8> = (0..20).collect();
        assert_eq!(
            unhex(&hkdf_sha512(&[0u8; 20], &ikm, b"", 136)),
            concat!(
                "77d34b77c0d231413927efebbedc0c7b162a5d2f4ff8cfe6f9e98d58b6d34308",
                "bcaa7cee868907778b47fbe3c481857ed2298456256df57d09cfdba09c0c8319",
                "8ee03afea4f0aa759b738319679d0061c38b6b669281348dac4d47ce927d9880",
                "0483e966a0175caf687e1a9986c5250a29b54c10e4a61021c4f36070d25fe973",
                "2060b6f1a7ee9b8b",
            ),
            "a 136-byte request spans three blocks"
        );

        // The empty-salt branch.
        assert_eq!(
            unhex(&hkdf_sha512(b"", b"ikm", b"info", 42)),
            concat!(
                "3a602ee52593d4f927d57495b18ea66a5f4cf7dfdb1a7ddaf22459db5d3da294",
                "5996e622e2e15e5411f9",
            )
        );
    }

    #[test]
    fn derive_key_is_thirtytwo_bytes_of_hkdf() {
        let ikm: Vec<u8> = (0..64).collect();
        assert_eq!(
            derive_key("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info", &ikm).to_vec(),
            hkdf_sha512(b"Pair-Setup-Encrypt-Salt", &ikm, b"Pair-Setup-Encrypt-Info", 32)
        );
        assert_ne!(
            derive_key("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info", &ikm),
            derive_key("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info", &ikm[..32]),
            "the whole session key goes into the derivation"
        );
    }

    /// A receiver's `H(N) XOR H(g)` style intermediate is 64 bytes; the tests
    /// elsewhere depend on the digest being exactly that wide.
    #[test]
    fn the_digest_is_sixtyfour_bytes() {
        assert_eq!(hmac_sha512(b"k", b"d").len(), DIGEST);
        assert_eq!(hex("00").len(), 1);
    }
}
