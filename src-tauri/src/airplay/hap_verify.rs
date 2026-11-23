//! HAP `pair-verify`: the TLV8 exchange a receiver demands from a sender it has
//! paired with.
//!
//! The legacy form in [`crate::airplay::pairing`] proves possession of an
//! ephemeral key and nothing else, which is why an unpaired Windows machine can
//! use it against a receiver that trusts its network. A receiver with a password
//! will not: it answers 403 until the sender proves it holds the long-term
//! ed25519 identity that pair-setup stored, and that proof is this exchange.
//!
//! ```text
//! M1  {Seq=1, PublicKey=x}                                  our ephemeral X25519
//! M2  {Seq=2, PublicKey=y, EncryptedData}                    y, and their signature
//! M3  {Seq=3, EncryptedData}                                 our signature
//! M4  {Seq=4}                                                acknowledged, empty
//! ```
//!
//! Both encrypted halves are ChaCha20-Poly1305 under the same session key, with
//! `PV-Msg02` / `PV-Msg03` as the nonce label, and each carries an identifier
//! and a signature over three things in a fixed order — one order for what the
//! receiver signs, another for what we sign. The receiver's signature covers
//! `y ‖ their id ‖ x`, ours `x ‖ our id ‖ y`.
//!
//! The X25519 shared secret outlives the exchange twice: it is the key material
//! for the encrypted control channel ([`HapVerify::control_keys`]), and it is
//! half of the mirrored-audio key derivation in [`crate::airplay::mirror`].

use anyhow::{bail, Context, Result};

use crate::airplay::chacha;
use crate::airplay::kdf::derive_key;
use crate::airplay::nacl;
use crate::airplay::pair_setup::Credentials;
use crate::airplay::tlv::{self, Tlv8, ENCRYPTED_DATA, IDENTIFIER, PUBLIC_KEY, SEQUENCE, SIGNATURE};

const BASE_POINT: [u8; 32] = {
    let mut point = [0u8; 32];
    point[0] = 9;
    point
};

const VERIFY_SALT: &str = "Pair-Verify-Encrypt-Salt";
const VERIFY_INFO: &str = "Pair-Verify-Encrypt-Info";
/// The labels the encrypted control channel's two keys come out of. They are
/// shared with transient pairing, which has no X25519 secret but the same
/// channel.
pub const CONTROL_SALT: &str = "Control-Salt";
pub const CONTROL_WRITE_INFO: &str = "Control-Write-Encryption-Key";
pub const CONTROL_READ_INFO: &str = "Control-Read-Encryption-Key";

/// One pair-verify in progress, holding the credentials it proves.
pub struct HapVerify {
    credentials: Credentials,
    x_secret: [u8; 32],
    x_public: [u8; 32],
    shared: Option<[u8; 32]>,
    session_key: Option<[u8; 32]>,
}

impl HapVerify {
    /// Fresh ephemeral X25519 keys for one connection. They are not the
    /// identity — that is `credentials` — so a reused secret would only expose
    /// this session's control channel.
    pub fn start(credentials: &Credentials) -> Self {
        Self::with_secrets(credentials, rand::random())
    }

    pub fn with_secrets(credentials: &Credentials, x_secret: [u8; 32]) -> Self {
        Self {
            credentials: credentials.clone(),
            x_public: nacl::x25519(&x_secret, &BASE_POINT),
            x_secret,
            shared: None,
            session_key: None,
        }
    }

    /// M1: the ephemeral public key, and nothing that identifies us yet.
    pub fn m1(&self) -> Vec<u8> {
        let mut request = Tlv8::new();
        request.add(SEQUENCE, &[1]).add(PUBLIC_KEY, &self.x_public);
        request.encoded()
    }

    /// Read M2 — the receiver's key, identifier and signature — and produce M3.
    ///
    /// The identifier is checked before the signature because a signature that
    /// verifies against an identity the receiver did not claim would mean the
    /// credentials belong to a different device.
    pub fn m3(&mut self, reply: &[u8]) -> Result<Vec<u8>> {
        let pairing = Tlv8::decode(reply).map_err(|e| at("pair-verify M2", e))?;
        if let Some(code) = pairing.error() {
            bail!("pair-verify M2: {}", tlv::error_name(code));
        }
        if pairing.sequence() != Some(2) {
            bail!(
                "pair-verify M2 answered step {}",
                pairing.sequence().unwrap_or(0)
            );
        }
        let theirs = pairing
            .value(PUBLIC_KEY)
            .context("pair-verify M2 carried no public key")?
            .to_vec();
        let theirs_key: [u8; 32] = theirs
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("pair-verify M2 key is not 32 bytes"))?;

        let shared = nacl::x25519(&self.x_secret, &theirs_key);
        let session_key = derive_key(VERIFY_SALT, VERIFY_INFO, &shared);
        self.shared = Some(shared);
        self.session_key = Some(session_key);

        let sealed = pairing
            .value(ENCRYPTED_DATA)
            .context("pair-verify M2 carried no encrypted proof")?;
        let opened = chacha::open_labelled(&session_key, b"PV-Msg02", sealed)
            .map_err(|e| at("pair-verify M2", e))?;
        let proof = Tlv8::decode(&opened).map_err(|e| at("pair-verify M2", e))?;

        let their_id = proof
            .value(IDENTIFIER)
            .context("pair-verify M2 named no identifier")?;
        if their_id != self.credentials.atv_id.as_slice() {
            bail!(
                "pair-verify M2 answered as a different receiver than the one we paired with"
            );
        }
        let signature: [u8; 64] = proof
            .value(SIGNATURE)
            .context("pair-verify M2 carried no signature")?
            .try_into()
            .map_err(|_| anyhow::anyhow!("pair-verify M2 signature is not 64 bytes"))?;
        let signed = [theirs.as_slice(), their_id, &self.x_public].concat();
        if !nacl::ed25519_verify(&self.credentials.ltpk, &signed, &signature) {
            bail!(
                "the receiver's pair-verify signature did not verify against the                  identity it paired with"
            );
        }

        let signed =
            [&self.x_public[..], &self.credentials.client_id, theirs.as_slice()].concat();
        let mut payload = Tlv8::new();
        payload
            .add(IDENTIFIER, &self.credentials.client_id)
            .add(SIGNATURE, &nacl::ed25519_sign(&self.credentials.ltsk, &signed));

        let mut request = Tlv8::new();
        request.add(SEQUENCE, &[3]).add(
            ENCRYPTED_DATA,
            &chacha::seal_labelled(&session_key, b"PV-Msg03", &payload.encoded()),
        );
        Ok(request.encoded())
    }

    /// The X25519 secret both sides now hold. The receiver's M4 carries nothing
    /// that could change it.
    pub fn shared_secret(&self) -> Result<[u8; 32]> {
        self.shared
            .context("pair-verify has not completed, so there is no shared secret")
    }

    /// The two keys of the encrypted control channel, `(write, read)`.
    ///
    /// The direction matters: sending with the read key is a tag failure on the
    /// receiver's first reply, which looks like a corrupted session rather than
    /// a swapped key.
    pub fn control_keys(&self) -> Result<([u8; 32], [u8; 32])> {
        let shared = self.shared_secret()?;
        Ok((
            derive_key(CONTROL_SALT, CONTROL_WRITE_INFO, &shared),
            derive_key(CONTROL_SALT, CONTROL_READ_INFO, &shared),
        ))
    }
}

fn at(step: &str, e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{step}: {:#}", e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    /// What the recorded pair-setup replay leaves behind: our seed and pairing
    /// id, and the receiver's identity as M6 handed it over.
    fn recorded_credentials() -> Credentials {
        Credentials {
            ltsk: [0xA1; 32],
            ltpk: bytes("0b47823e71095dd59be78ac271c576ef389f87b64561ab07cf9a4ebcd02d2041")
                .try_into()
                .unwrap(),
            atv_id: b"5d797fd3-3538-427e-a47b-a32fc6cf3a6a".to_vec(),
            client_id: b"2e4c7a31-9b7d-4e5f-8a10-bcdef0123456".to_vec(),
            password: None,
        }
    }

    // Recorded from the same reference implementation as the pair-setup replay,
    // with the sender's X25519 private fixed at 0xC3 repeated.
    const PV_M1: &str = "0601010320bfda3768f927db529fe9f0f6ee4ba469e432c93bb6fbb8ed5d04e87ed0a45d7b";
    const PV_SHARED: &str = "ef2462e1fe8a5be10bf5c0b5a1be7ad31d9736617ee177fa68bdc2d5a50afb46";
    const PV_M2: &str = "0601020320ad438bfae31f6c093d61d4339255ea798092c9fadd07b97827f4b0ae9dee7c1c0578c10a1b5470619ebbc0c92ab1d12201fd2cba0d5cdd25b361b447529e23d453ae44a2785f32a3e9a72896ccc5f1b1e9447505b5866385b297ec581dacfded9cab9a535d3a629bca9842c7408db2947bafd1df90388423ab4a17a7446240552577ef93ee945014c895bfbf451d3cef85b58b3b76ec5069b9c4";
    const PV_M3: &str = "0601030578f6bef316acd0236bd6ec6e0e621294a3a54ec870d0b41fa76fb9a53f7fe13294de65545c789d5dde72e079dca5096e18306f48a9f7ab24393cbb872843d7e4e4cc2df84eb5187878e20c26297eb8506e83ebd81a077902ee6eaa446b7ba75b38572a137ad98c39905c1afb9463aae0125daeed8128aa7588";
    const CONTROL_WRITE: &str = "30a8eae310bed87b13f01b0c3cb1e1829489784e58d2f4872e47a620de3a8834";
    const CONTROL_READ: &str = "0307c7054ba62a493296239d3abe3f31c6bb0395e1222bff11cba5524623cf52";

    fn sender() -> HapVerify {
        HapVerify::with_secrets(&recorded_credentials(), [0xC3; 32])
    }

    /// The whole exchange against a recorded receiver reply: the same M1 and M3
    /// bytes, the same shared secret, the same two control keys.
    #[test]
    fn an_exchange_replays_the_recorded_verify() {
        let mut verify = sender();
        assert_eq!(verify.m1(), bytes(PV_M1));

        let m3 = verify.m3(&bytes(PV_M2)).expect("M2 verifies");
        assert_eq!(m3, bytes(PV_M3), "M3 is our signed identity");

        assert_eq!(
            verify.shared_secret().unwrap().to_vec(),
            bytes(PV_SHARED),
            "the two sides must agree on the X25519 secret"
        );
        let (write, read) = verify.control_keys().unwrap();
        assert_eq!(write.to_vec(), bytes(CONTROL_WRITE));
        assert_eq!(read.to_vec(), bytes(CONTROL_READ));
        assert_ne!(write, read, "the two directions must not share a key");
    }

    /// A receiver that signs with a key we did not pair with is refused, even
    /// though it holds the session key and can produce a well-formed envelope.
    #[test]
    fn a_reply_from_a_different_identity_is_refused() {
        let mut credentials = recorded_credentials();
        credentials.ltpk[0] ^= 1;
        let mut verify = HapVerify::with_secrets(&credentials, [0xC3; 32]);
        let error = verify
            .m3(&bytes(PV_M2))
            .expect_err("a changed identity must not verify");
        assert!(error.to_string().contains("signature"), "{error}");
        assert!(verify.shared_secret().is_ok(), "the envelope still opened");
    }

    /// The identifier is checked on its own: an impostor that signs correctly
    /// but answers as another device is still not the receiver we paired with.
    #[test]
    fn a_reply_for_another_receiver_is_refused() {
        let mut credentials = recorded_credentials();
        credentials.atv_id = b"another-receiver".to_vec();
        let mut verify = HapVerify::with_secrets(&credentials, [0xC3; 32]);
        let error = verify
            .m3(&bytes(PV_M2))
            .expect_err("an identifier we never paired with must be refused");
        assert!(error.to_string().contains("different receiver"), "{error}");
    }

    /// A reply that is not step 2, or not TLV8, is a protocol error rather than
    /// something to decrypt with a key that does not exist yet.
    #[test]
    fn a_malformed_reply_is_refused() {
        let mut verify = sender();
        assert!(verify.m3(b"\x00\x01\x00").is_err());
        let wrong_step = Tlv8::new().add(SEQUENCE, &[4]).encoded();
        assert!(verify.m3(&wrong_step).unwrap_err().to_string().contains("step 4"));
    }
}
