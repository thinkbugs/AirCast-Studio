//! The AirPlay 1 cryptography: the fixed RAOP RSA identity, AES-128-CBC, the
//! AES-128-CTR keystream and the little bit of base64 the RTSP/SDP layer needs.
//!
//! The primitives come from RustCrypto (`rsa`, `aes`, `sha1`) rather than the
//! platform's crypto library, so the same code serves Windows and macOS and the
//! test vectors below pin it to OpenSSL on every build.

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use rand::rngs::OsRng;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::{Oaep, Pkcs1v15Encrypt, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;

use crate::receiver::error::{CastError, CastResult};

// The AirPort Express key, PKCS#1 DER, base64 without the PEM armour. Public
// knowledge, embedded by every AirPlay 1 receiver because senders insist on it.
const RAOP_KEY_DER: &str = "\
MIIEpQIBAAKCAQEA59dE8qLieItsH1WgjrcFRKj6eUWqi+bGLOX1HL3U3GhC/j0Qg90u3sG/1CUt\
wC5vOYvfDmFI6oSFXi5ELabWJmT2dKHzBJKa3k9ok+8t9ucRqMd6DZHJ2YCCLlDRKSKv6kDqnw4U\
wPdpOMXziC/AMj3Z/lUVX1G7WSHCAWKf1zNS1eLvqr+boEjXuBOitnZ/bDzPHrTOZz0Dew0uowxf\
/+sG+NCK3eQJVxqcaJ/vEHKIVd2M+5qL71yJQ+87X6oV3eaYvt3zWZYD6z5vYTcrtij2VZ9Zmni/\
UAaHqn9JdsBWLUEpVviYnhimNVvYFZeCXg/IdTQ+x4IRdiXNv5hEewIDAQABAoIBAQDl8Axy9XfW\
BLmkzkEiqoSwF0PsmVrPzH9KsnwLGH+QZlvjWd8SWYGN7u1507HvhF5N3drJoVU3O14nDY4TFQAa\
LlJ9VM35AApXaLyY1ERrN7u9ALKd2LUwYhM7Km539O4yUFYikE2nIPscEsA5ltpxOgUGCY7b7ez5\
NtD6nL1ZKauw7aNXmVAvmJTcuPxWmoktF3gDJKK2wxZuNGcJE0uFQEG4Z3BrWP7yoNuSK3dii2jm\
lpPHr0O/KnPQtzI3eguhe0TwUem/eYSdyzMyVx/YpwkzwtYL3sR5k0o9rKQLtvLzfAqdBxBurciz\
aaA/L0HIgAmOit1GJA2saMxTVPNhAoGBAPfgv1oeZxgxmotiCcMXFEQEWflzhWYTsXrhUIuz5jFu\
a39GLS99ZEErhLdrwj8rDDViRVJ5skOp9zFvlYAHs0xh92ji1E7V/ysnKBfsMrPkk5KSKPrnjndM\
oPdevWnVkgJ5jxFuNgxkOLMuG9i53B4yMvDTCRiIPMQ++N2iLDaRAoGBAO9v//mU8eVkQaoANf0Z\
oMjW8CN4xwWA2cSEIHkd9AfFkftuv8oyLDCG3ZAf0vrhrrtkrfa7ef+AUb69DNggq4mHQAYBp7L+\
k5DKzJrKuO0r+R0YbY9pZD1+/g9dVt91d6LQNepUE/yY2PP5CNoFmjedpLHMOPFdVgqDzDFxU8hL\
AoGBANDrr7xAJbqBjHVwIzQ4To9pb4BNeqDndk5Qe7fT3+/H1njGaC0/rXE0Qb7q5ySgnsCb3DvA\
cJyRM9SJ7OKlGt0FMSdJD5KG0XPIpAVNwgpXXH5MDJg09KHeh0kXo+QA6viFBi21y340NonnEfdf\
54PX4ZGS/Xac1UK+pLkBB+zRAoGAf0AY3H3qKS2lMEI4bzEFoHeK3G895pDaK3TFBVmD7fV0Zhov\
17fegFPMwOII8MisYm9ZfT2Z0s5Ro3s5rkt+nvLAdfC/PYPKzTLalpGSwomSNYJcB9HNMlmhkGzc\
1JnLYT4iyUyx6pcZBmCd8bD0iwY/FzcgNDaUmbX9+XDvRA0CgYEAkE7pIPlE71qvfJQgoA9em0gI\
LAuE4Pu13aKiJnfft7hIjbK+5kyb3TysZvoyDnb3HOKvInK7vXbKuU4ISgxB2bB3HcYzQMGsz1qJ\
2gG0N5hvJpzwwhbhXqFKA4zaaSrw622wDniAK5MlIE0tIAKKP4yxNGjoD2QYjhBGuhvkWKY=";

fn rsa_failed() -> CastError {
    CastError::Malformed("rsa operation failed")
}

/// The RAOP identity: one RSA key, used both to unwrap session AES keys and to
/// answer `Apple-Challenge`.
pub struct RsaIdentity {
    key: RsaPrivateKey,
}

impl RsaIdentity {
    pub fn raop() -> CastResult<Self> {
        let der = base64_decode(RAOP_KEY_DER).ok_or(CastError::Malformed("raop key"))?;
        let key =
            RsaPrivateKey::from_pkcs1_der(&der).map_err(|_| CastError::Malformed("raop key"))?;
        Ok(Self { key })
    }

    fn public(&self) -> RsaPublicKey {
        RsaPublicKey::from(&self.key)
    }

    /// Unwraps `a=rsaaeskey` into the 16-byte AES key. RAOP uses OAEP with
    /// SHA-1, which is what every sender emits, including current iTunes.
    pub fn unwrap_aes_key(&self, wrapped: &[u8]) -> CastResult<Vec<u8>> {
        self.key
            .decrypt(Oaep::new::<Sha1>(), wrapped)
            .map_err(|_| rsa_failed())
    }

    /// Encrypts with the public half of the identity, so one identity can both
    /// play a receiver and simulate a sender.
    pub fn wrap_aes_key(&self, key: &[u8]) -> CastResult<Vec<u8>> {
        self.public()
            .encrypt(&mut OsRng, Oaep::new::<Sha1>(), key)
            .map_err(|_| rsa_failed())
    }

    /// The same wrap under PKCS#1 v1.5, the padding the AirPlay 1 *mirror* line
    /// uses where RAOP audio uses OAEP.
    pub fn wrap_aes_key_pkcs1(&self, key: &[u8]) -> CastResult<Vec<u8>> {
        self.public()
            .encrypt(&mut OsRng, Pkcs1v15Encrypt, key)
            .map_err(|_| rsa_failed())
    }

    /// Unwraps a PKCS#1 v1.5 blob, which is what a sender of the mirror line
    /// hands a receiver of the same line.
    pub fn unwrap_aes_key_pkcs1(&self, wrapped: &[u8]) -> CastResult<Vec<u8>> {
        self.key
            .decrypt(Pkcs1v15Encrypt, wrapped)
            .map_err(|_| rsa_failed())
    }

    /// The `Apple-Response` value: PKCS#1 v1.5 private-key operation over the
    /// challenge, address and MAC, with no digest.
    pub fn answer_challenge(
        &self,
        challenge: &[u8],
        address: [u8; 4],
        mac: [u8; 6],
    ) -> CastResult<String> {
        let mut buf = Vec::with_capacity(48);
        buf.extend_from_slice(challenge);
        buf.extend_from_slice(&address);
        buf.extend_from_slice(&mac);
        if buf.len() < 32 {
            buf.resize(32, 0);
        }
        // `new_unprefixed` signs the bytes themselves: no DigestInfo is
        // prepended, which is what RAOP asks of the private operation here.
        let out = self
            .key
            .sign_with_rng(&mut OsRng, Pkcs1v15Sign::new_unprefixed(), &buf)
            .map_err(|_| rsa_failed())?;
        Ok(base64_encode(&out).trim_end_matches('=').to_string())
    }
}

/// AES-128-CBC with the stream's fixed IV, exactly as RAOP applies it.
pub struct AesStream {
    cipher: Aes128,
    iv: [u8; 16],
}

impl AesStream {
    pub fn new(key: &[u8], iv: &[u8]) -> CastResult<Self> {
        if key.len() != 16 || iv.len() != 16 {
            return Err(CastError::Malformed("aes key or iv is not 16 bytes"));
        }
        let cipher =
            Aes128::new_from_slice(key).map_err(|_| CastError::Malformed("aes key or iv is not 16 bytes"))?;
        let mut iv_bytes = [0u8; 16];
        iv_bytes.copy_from_slice(iv);
        Ok(Self {
            cipher,
            iv: iv_bytes,
        })
    }

    /// Decrypts `data`, which must be a multiple of 16 bytes. Each call starts
    /// from the sender's fixed IV.
    pub fn decrypt(&self, data: &[u8]) -> CastResult<Vec<u8>> {
        if data.is_empty() || data.len() % 16 != 0 {
            return Err(CastError::Malformed("aes payload is not a block multiple"));
        }
        let mut out = data.to_vec();
        let mut prev = self.iv;
        for slot in out.chunks_exact_mut(16) {
            let mut block = aes::Block::clone_from_slice(slot);
            let cipher_block = block;
            self.cipher.decrypt_block(&mut block);
            for (byte, (plain, chain)) in slot
                .iter_mut()
                .zip(block.iter().zip(prev.iter()))
            {
                *byte = plain ^ chain;
            }
            prev.copy_from_slice(&cipher_block);
        }
        Ok(out)
    }

    /// Encrypts a block-multiple payload with the fixed stream IV. The sender
    /// side of the same wire format, used by `airplay-probe --selftest`.
    pub fn encrypt(&self, data: &[u8]) -> CastResult<Vec<u8>> {
        if data.is_empty() || data.len() % 16 != 0 {
            return Err(CastError::Malformed("aes payload is not a block multiple"));
        }
        let mut out = data.to_vec();
        let mut prev = self.iv;
        for slot in out.chunks_exact_mut(16) {
            for (byte, chain) in slot.iter_mut().zip(prev.iter()) {
                *byte ^= chain;
            }
            let mut block = aes::Block::clone_from_slice(slot);
            self.cipher.encrypt_block(&mut block);
            prev.copy_from_slice(&block);
            slot.copy_from_slice(&block);
        }
        Ok(out)
    }
}

/// AES-128-CTR as AirPlay uses it: one long keystream that starts at the IV and
/// survives across messages.
///
/// Pair-verify encrypts two 64-byte signatures with the same cipher (the second
/// must continue where the first stopped), and the mirroring stream treats
/// every frame as a continuation of one stream. A per-call CTR API would restart
/// the counter each time and break both, so this keeps the counter and the
/// partially-consumed keystream block between calls.
///
/// The AES block is ECB; the counter is incremented here, big-endian, the way
/// every CTR specification defines it.
const KEYSTREAM_BLOCKS: usize = 2048;
const KEYSTREAM_BYTES: usize = KEYSTREAM_BLOCKS * 16;

pub struct AesCtr {
    cipher: Aes128,
    /// The next counter that has not been written into `keystream`.
    counter: [u8; 16],
    keystream: Box<[u8; KEYSTREAM_BYTES]>,
    /// Next unused byte in `keystream`; `KEYSTREAM_BYTES` means exhausted.
    offset: usize,
}

impl AesCtr {
    pub fn new(key: &[u8], iv: &[u8]) -> CastResult<Self> {
        if key.len() != 16 || iv.len() != 16 {
            return Err(CastError::Malformed("aes key or iv is not 16 bytes"));
        }
        let cipher =
            Aes128::new_from_slice(key).map_err(|_| CastError::Malformed("aes key or iv is not 16 bytes"))?;
        let mut counter = [0u8; 16];
        counter.copy_from_slice(iv);
        Ok(Self {
            cipher,
            counter,
            keystream: Box::new([0u8; KEYSTREAM_BYTES]),
            offset: KEYSTREAM_BYTES,
        })
    }

    fn refill(&mut self) -> CastResult<()> {
        // Lay the next `KEYSTREAM_BLOCKS` counters out back to back and encrypt
        // each one as a single ECB block. The counter is big-endian, so a u128
        // add is the same increment the block loop used to do by hand.
        let value = u128::from_be_bytes(self.counter);
        for (block, index) in self
            .keystream
            .chunks_exact_mut(16)
            .zip(0..KEYSTREAM_BLOCKS as u128)
        {
            block.copy_from_slice(&value.wrapping_add(index).to_be_bytes());
        }
        for slot in self.keystream.chunks_exact_mut(16) {
            let mut block = aes::Block::clone_from_slice(slot);
            self.cipher.encrypt_block(&mut block);
            slot.copy_from_slice(&block);
        }
        self.counter = value.wrapping_add(KEYSTREAM_BLOCKS as u128).to_be_bytes();
        self.offset = 0;
        Ok(())
    }

    /// XORs the keystream into `data` in place. Encryption and decryption are
    /// the same operation in CTR mode.
    pub fn apply_keystream(&mut self, data: &mut [u8]) -> CastResult<()> {
        let mut at = 0usize;
        while at < data.len() {
            if self.offset == KEYSTREAM_BYTES {
                self.refill()?;
            }
            let take = (KEYSTREAM_BYTES - self.offset).min(data.len() - at);
            let end = self.offset + take;
            for (byte, key) in data[at..at + take]
                .iter_mut()
                .zip(self.keystream[self.offset..end].iter())
            {
                *byte ^= key;
            }
            self.offset = end;
            at += take;
        }
        Ok(())
    }

    pub fn process(&mut self, data: &[u8]) -> CastResult<Vec<u8>> {
        let mut out = data.to_vec();
        self.apply_keystream(&mut out)?;
        Ok(out)
    }
}


const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (a << 16) | (b << 8) | c;
        out.push(B64[(triple >> 18) as usize & 63] as char);
        out.push(B64[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        } as u32;
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ----------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_and_ignores_padding() {
        for case in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0u8, 255, 128, 3]] {
            let encoded = base64_encode(case);
            assert_eq!(base64_decode(&encoded).unwrap(), case);
        }
        assert_eq!(base64_decode("aGVs\nbG8=").unwrap(), b"hello");
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn the_raop_key_imports_and_unwraps_the_session_key() {
        let identity = RsaIdentity::raop().expect("import raop key");
        // Produced by Node: RSA-OAEP(SHA-1) of the fixed key 000102…0f.
        let wrapped = base64_decode(
            "uiWSo+WEKHGnnyklbJkT+MFvoY3aHDtk071mtQ0iH25ZV3UAXa/0Cc6J38IGvxUxgcnMwA/e60pgFRiec+\
             lnEKLADOK8XN8qYNh1Gu7sY9xGbpmUkZcbGfKrDnRn3KB3uVrvWto7zp8ahh+X5RXt8oKKqUAZ3iN4vF+67\
             c7RirQucaoeyVxGlAqvpb9TNZ37v6VVJ7LaMJ9rq9xlydBgQxebqvz3MZc8CqcuVM1XDVPa1JI7jV4MnAVS\
             IgyKCmBzMBl4izA2pWyIozc8mE2Cb5W2HvHMFIi7gjGMJvD6DLu+ItqwmqONUeFpO8rhMZSaZ+IabWVYmU\
             OgCrm5YXUjog==",
        )
        .unwrap();
        let key = identity.unwrap_aes_key(&wrapped).expect("unwrap");
        assert_eq!(key, (0u8..16).collect::<Vec<_>>());
    }

    /// The same fixed key in the other padding, so the private operation is
    /// checked against OpenSSL rather than against this file's own encrypt.
    ///
    /// Vector from `.verify/raop-padding-oracle.cjs` — Node's `publicEncrypt`
    /// with `RSA_PKCS1_PADDING`. It is only ever an input: v1.5 padding is
    /// randomised, so the sender's blob never matches these bytes.
    #[test]
    fn the_raop_key_unwraps_a_pkcs1_wrapped_session_key() {
        let identity = RsaIdentity::raop().expect("import raop key");
        let wrapped = base64_decode(
            "JDbfYxU5UAlF5wZIApC5BrnvWFcVAS2RtfGeic9ld9gW0aD3jaa6ZM4AxP+GTeo2Hak+ojGnC5MESFX3YUQ1BtpQAfci1aqv\
             QBqBV5VJDPZLGUVYCqRm9RzAfj9Le4+tSOTy95IqyuWpSzFu6jwCUNT8Zelp+B+MABmrZoizv5a+PaTyM5sFFU/OFMT+Z2vE\
             jrzwWyaN+3tCgBzhAhYEyrgi+BS4vs+6Cf1CNcApGJtU2ll4S4EIS11V/4MEjzC8rWXNXfUaq4T1d7BSeRdVe99jlS7GX1lS\
             7ZejG8qLwNFCr9KDiqXaHpmKX5Clw9hWl/snwAlVXuXBzWMkgIBErg==",
        )
        .unwrap();
        let key = identity.unwrap_aes_key_pkcs1(&wrapped).expect("unwrap pkcs1");
        assert_eq!(key, (0u8..16).collect::<Vec<_>>());
    }

    /// The two paddings are separate rungs, not one rung with two names.
    ///
    /// A receiver that is handed a blob in the padding it does not read does not
    /// say so — the `SETUP` is answered `200` either way — so the rungs have to
    /// be distinguishable here. If CNG ever decoded across the two, a pinned
    /// cell would be measuring the default and reporting itself as the pin.
    #[test]
    fn the_two_wrappings_are_not_interchangeable() {
        let identity = RsaIdentity::raop().expect("import raop key");
        let key: Vec<u8> = (0u8..16).collect();
        let oaep = identity.wrap_aes_key(&key).expect("wrap oaep");
        let pkcs1 = identity.wrap_aes_key_pkcs1(&key).expect("wrap pkcs1");
        assert_eq!(oaep.len(), 256);
        assert_eq!(pkcs1.len(), 256);
        assert_eq!(identity.unwrap_aes_key(&oaep).expect("oaep round trip"), key);
        assert_eq!(
            identity.unwrap_aes_key_pkcs1(&pkcs1).expect("pkcs1 round trip"),
            key
        );
        assert_ne!(
            identity.unwrap_aes_key(&pkcs1).unwrap_or_default(),
            key,
            "a v1.5 blob decoded as OAEP would make the two rungs one rung"
        );
        assert_ne!(
            identity.unwrap_aes_key_pkcs1(&oaep).unwrap_or_default(),
            key,
            "an OAEP blob decoded as v1.5 would make the two rungs one rung"
        );
    }

    #[test]
    fn a_challenge_response_matches_the_openssl_private_operation() {
        let identity = RsaIdentity::raop().expect("import raop key");
        let challenge: Vec<u8> = (1..=32u8).collect();
        let response = identity
            .answer_challenge(&challenge, [192, 168, 0, 52], [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff])
            .expect("answer");
        // Node `privateEncrypt` with RSA_PKCS1_PADDING over challenge||ip||mac,
        // base64 with the '=' padding shairport-sync also strips.
        assert_eq!(
            response,
            "XtsaBExgKvtgBbeSoauJF1S4a9CCsQwkXD61kom5Q69xqI0qlFt5YuX28fM0xbnnlwQZM9zCTHhfzyr2+cqrXy\
             TggpkovTghf+knUQ3Jvi/V8V0f/VL2GHPCyh3V2/zW9sROFJ5+9+m0+gJKhrN8zo7bGjCv6lrkm4U79psZ/ytSUp\
             5gJN2646YfpdohY5QpYtbmMLyoMLuqtuh2Rcpdq19sWBFf38ec6EPmuV3wkPaPg11mX2IHrikRFkndKoW2ZVt5XoH\
             9Ghi+tD57ittmn+UmC0/a4tUf2YDwCV+lgFlICKAaTgwAA/6A0h7nd8/95X0p34wdAr8zgmHjx8xNOA"
        );
    }

    #[test]
    fn aes_cbc_decrypts_one_pcm_block() {
        let key: Vec<u8> = (0u8..16).collect();
        // The sender uses the same IV for every packet in the stream.
        let iv: Vec<u8> = (16u8..32).collect();
        let cipher = base64_decode("Vd9aejp8MXuyQbv/I70cER7JGr4S7/gnAjVMAjzubHmSn4U+O6AxpOp0g8Ec1DTieE8n/Bj/fi5c/GbU7TXaFg==")
            .unwrap();
        let aes = AesStream::new(&key, &iv).expect("aes");
        let packet = aes.decrypt(&cipher).expect("decrypt");
        for i in 0..16i16 {
            let left = i16::from_le_bytes([packet[(i as usize) * 4], packet[(i as usize) * 4 + 1]]);
            let right =
                i16::from_le_bytes([packet[(i as usize) * 4 + 2], packet[(i as usize) * 4 + 3]]);
            assert_eq!(left, i % 1000);
            assert_eq!(right, -(i % 1000));
        }
    }

    #[test]
    fn a_payload_off_the_block_grid_is_refused() {
        let aes = AesStream::new(&(0u8..16).collect::<Vec<_>>(), &(16u8..32).collect::<Vec<_>>())
            .expect("aes");
        let bad = vec![0u8; 15];
        assert!(aes.decrypt(&bad).is_err());
        assert!(aes.encrypt(&bad).is_err());
    }

    #[test]
    fn wrapping_and_unwrapping_the_session_key_round_trips() {
        let identity = RsaIdentity::raop().expect("import raop key");
        let key: Vec<u8> = (0u8..16).map(|byte| byte * 3).collect();
        let wrapped = identity.wrap_aes_key(&key).expect("wrap");
        assert_eq!(wrapped.len(), 256);
        assert_eq!(identity.unwrap_aes_key(&wrapped).unwrap(), key);
    }

    #[test]
    fn aes_encrypt_is_the_inverse_of_decrypt() {
        let aes = AesStream::new(&(0u8..16).collect::<Vec<_>>(), &(16u8..32).collect::<Vec<_>>())
            .expect("aes");
        let mut plain = vec![0u8; 1408];
        for (at, byte) in plain.iter_mut().enumerate() {
            *byte = (at * 7) as u8;
        }
        let cipher = aes.encrypt(&plain).expect("encrypt");
        assert_ne!(cipher, plain);
        assert_eq!(aes.decrypt(&cipher).unwrap(), plain);
    }

    const CTR_KEY: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    const CTR_IV: [u8; 16] = [
        0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe,
        0xff,
    ];
    const CTR_PLAIN: &str = concat!(
        "6bc1bee22e409f96e93d7e117393172a",
        "ae2d8a571e03ac9c9eb76fac45af8e51",
        "30c81c46a35ce411e5fbc1191a0a52ef",
        "f69f2445df4f9b17ad2b417be66c3710"
    );

    fn hex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| {
                let pair = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(pair, 16).unwrap()
            })
            .collect()
    }

    #[test]
    fn aes_ctr_matches_the_nist_vector() {
        let mut cipher = AesCtr::new(&CTR_KEY, &CTR_IV).expect("ctr");
        let out = cipher.process(&hex(CTR_PLAIN)).expect("process");
        assert_eq!(out, hex("874d6191b620e3261bef6864990db6ce\
                             9806f66b7970fdff8617187bb9fffdff\
                             5ae4df3edbd5d35e5b4f09020db03eab\
                             1e031dda2fbe03d1792170a0f3009cee"));
    }

    #[test]
    fn aes_ctr_carries_a_partial_block_across_calls() {
        // 37 bytes is deliberately not a block multiple: the second call has to
        // resume inside the keystream block rather than restart the counter.
        let plain = hex("00112233445566778899aabbccddeeff\
                         0102030405060708090a0b0c0d0e0f10\
                         1112131415161718191a1b1c1d1e1f20\
                         21222324");
        let expected = hex("ec9dfd40dc351ac77a4bbcce26434f1b\
                            37297f386275566b11aa7cdbf15e7cbe\
                            7b3ed06c6d9f2057a7aed3070aa47364\
                            c9be1abb");
        let mut cipher = AesCtr::new(&CTR_KEY, &CTR_IV).expect("ctr");
        let mut out = Vec::new();
        for chunk in plain.chunks(5) {
            out.extend(cipher.process(chunk).expect("chunk"));
        }
        assert_eq!(out, expected);

        let mut whole = AesCtr::new(&CTR_KEY, &CTR_IV).expect("ctr");
        assert_eq!(whole.process(&plain).unwrap(), expected);
    }

    /// Throughput gate for the mirror path. A 1080p60 sender pushes roughly
    /// 12 MB/s of H.264 through here on the socket thread, and any per-block
    /// cost that is paid one call at a time shows up as growing end-to-end
    /// latency rather than as a wrong byte.
    #[test]
    #[ignore = "throughput benchmark; run with --ignored"]
    fn aes_ctr_sustains_a_mirror_stream() {
        let mut cipher = AesCtr::new(&CTR_KEY, &CTR_IV).expect("ctr");
        let mut frame = vec![0u8; 200_000];
        let started = std::time::Instant::now();
        let mut frames = 0usize;
        while started.elapsed() < std::time::Duration::from_secs(2) {
            cipher.apply_keystream(&mut frame).expect("keystream");
            frames += 1;
        }
        let elapsed = started.elapsed().as_secs_f64();
        let megabytes = frames as f64 * frame.len() as f64 / 1_000_000.0;
        println!(
            "aes-ctr: {:.1} MB/s, {:.3} ms per 200 KB frame",
            megabytes / elapsed,
            elapsed * 1_000.0 / frames as f64
        );
    }

    #[test]
    fn pairing_ctr_continues_between_the_two_signatures() {
        // Key derivation matches pair-verify: SHA-512 of the label plus the
        // X25519 shared secret, truncated to 16 bytes. Both the key stream and
        // the two 64-byte ciphertexts were produced by Node's OpenSSL.
        let shared: Vec<u8> = (0..32u8).map(|index| index * 3 + 1).collect();
        let message: Vec<u8> = (0..64u32).map(|index| (255 - index * 2) as u8).collect();
        let key = sha512_label("Pair-Verify-AES-Key", &shared);
        let iv = sha512_label("Pair-Verify-AES-IV", &shared);
        assert_eq!(key, hex("7a535416d2bef69b2d8a80441c8b0422"));
        assert_eq!(iv, hex("2d2fb8bfbf4c9ea8a5d53e8934cdc45c"));

        let mut cipher = AesCtr::new(&key, &iv).expect("ctr");
        let first = cipher.process(&message).expect("first signature");
        assert_eq!(
            first,
            hex("122bfe0c0596e9fba86a3b17fcee0d1f\
                 184eb7bc35ead3d14d9eb4d6441e6e81\
                 354be2d03ede2f1f4f5fce6e2dac7a4b\
                 ccf4c08d531792c18c09ffc93cb020ba")
        );
        let second = cipher.process(&message.iter().rev().copied().collect::<Vec<_>>()).expect("second signature");
        assert_eq!(
            second,
            hex("694e2acfd4f2d94561b8a0b0e564c186\
                 f3436f51fabc9a7f61b03a519bbb3f7a\
                 44927aa75ea38e0b441c1cbcdccbd20c\
                 5dccd77e9dad4a552095ed963b68c477")
        );
    }

    fn sha512_label(label: &str, shared: &[u8]) -> Vec<u8> {
        use sha2::{Digest, Sha512};
        let mut hasher = Sha512::new();
        hasher.update(label.as_bytes());
        hasher.update(shared);
        hasher.finalize()[..16].to_vec()
    }
}
