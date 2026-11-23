//! HAP pair-setup — how a sender turns the code on the receiver's screen into a
//! long-term identity.
//!
//! A receiver that asks for a password admits nobody until it has paired with
//! somebody, and pairing is this six-message exchange: the sender asks for the
//! code (`/pair-pin-start`), the receiver answers M1 with an SRP salt and its
//! public value, both sides prove they know the code, and the sender finally
//! hands over an ed25519 identity that the receiver stores. Everything after
//! that is `pair-verify` against that identity, with no code in sight.
//!
//! ```text
//! M1  {Method=0, Seq=1}
//! M2  {Seq=2, Salt, PublicKey=B}
//! M3  {Seq=3, PublicKey=A, Proof=H(...)}                  both know the code
//! M4  {Proof=H(...), Seq=4}
//! M5  {Seq=5, EncryptedData=ChaCha20-Poly1305{ID, pk, sig, name}}
//! M6  {Seq=6, EncryptedData=ChaCha20-Poly1305{ID, pk, sig}}  → credentials
//! ```
//!
//! The two encrypted halves are the point: M5 proves the sender knows the SRP
//! session key without revealing it, and M6 is where the receiver's own identity
//! arrives, which the sender verifies before keeping it. What comes out is
//! [`Credentials`] — the seed the sender signs with from then on.
//!
//! The tests replay every message of a pairing that an independent
//! implementation performed, byte for byte, so a changed constant shows up as a
//! diff rather than as a receiver refusing a code nobody can re-test.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::airplay::chacha;
use crate::airplay::kdf::derive_key;
use crate::airplay::nacl;
use crate::airplay::srp::Srp;
use crate::airplay::tlv::{
    self, Tlv8, ENCRYPTED_DATA, FLAGS, IDENTIFIER, METHOD, NAME, PROOF, PUBLIC_KEY, SEQUENCE,
    SIGNATURE,
};

const CONTROLLER_SIGN_SALT: &str = "Pair-Setup-Controller-Sign-Salt";
const CONTROLLER_SIGN_INFO: &str = "Pair-Setup-Controller-Sign-Info";
const ACCESSORY_SIGN_SALT: &str = "Pair-Setup-Accessory-Sign-Salt";
const ACCESSORY_SIGN_INFO: &str = "Pair-Setup-Accessory-Sign-Info";
const ENCRYPT_SALT: &str = "Pair-Setup-Encrypt-Salt";
const ENCRYPT_INFO: &str = "Pair-Setup-Encrypt-Info";

/// Transient pairing takes the first four states with this PIN instead of a code
/// on screen. It is part of the protocol, not a secret: a receiver with no
/// password admits any sender whose proof matches this value.
pub const TRANSIENT_PIN: &str = "3939";
/// `kTLVType_Flags` value that marks a pair-setup request as transient.
const TRANSIENT_FLAG: u8 = 0x10;

/// What a pairing leaves behind, and the only thing a paired receiver will
/// accept afterwards. `ltsk` is the seed, never the key: the sender's public
/// identity is derived from it, and it doubles as the SRP private scalar for a
/// sender that has not paired yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub ltsk: [u8; 32],
    pub ltpk: [u8; 32],
    /// The receiver's identifier, as it named itself in M6.
    pub atv_id: Vec<u8>,
    /// Our identifier, as we named ourselves in M5.
    pub client_id: Vec<u8>,
    /// The password the pairing used. A receiver that gates the session with an
    /// HTTP Digest challenge wants it again on every SETUP; keeping it here
    /// saves asking the user twice. Pairings written before this field existed
    /// simply have none.
    #[serde(default)]
    pub password: Option<String>,
}

/// One pairing in progress. The state is not just the SRP session: a sender that
/// rebuilt it from scratch would re-run M1 and the receiver, which only ever
/// allows one pairing at a time, would answer `Busy`.
pub struct PairSetup {
    seed: [u8; 32],
    identity: [u8; 32],
    pairing_id: Vec<u8>,
    srp: Option<Srp>,
    encrypt_key: Option<[u8; 32]>,
}

impl PairSetup {
    /// A sender that has never paired: fresh identity, fresh pairing id.
    pub fn start() -> Self {
        Self::with_seed(rand::random(), &uuid4())
    }

    pub fn with_seed(seed: [u8; 32], pairing_id: &str) -> Self {
        Self {
            identity: nacl::ed25519_public_key(&seed),
            seed,
            pairing_id: pairing_id.as_bytes().to_vec(),
            srp: None,
            encrypt_key: None,
        }
    }

    pub fn pairing_id(&self) -> &[u8] {
        &self.pairing_id
    }

    /// The body of the first `POST /pair-setup`. It asks for the salt and the
    /// receiver's SRP value, and carries nothing else.
    pub fn m1(&self) -> Vec<u8> {
        let mut request = Tlv8::new();
        request.add(METHOD, &[0]).add(SEQUENCE, &[1]);
        request.encoded()
    }

    /// M1 for transient pairing: the same request plus the transient flag. The
    /// receiver answers with the same M2 and the exchange continues with
    /// [`TRANSIENT_PIN`] as the password.
    pub fn m1_transient(&self) -> Vec<u8> {
        let mut request = Tlv8::new();
        request
            .add(METHOD, &[0])
            .add(SEQUENCE, &[1])
            .add(FLAGS, &[TRANSIENT_FLAG]);
        request.encoded()
    }

    /// Read M4, check the receiver's proof, and hand back the SRP session key.
    ///
    /// Transient pairing ends here: there is no M5/M6 and no identity to keep.
    /// The key is the same one both sides hold, and it is what the encrypted
    /// control channel is derived from.
    pub fn transient_key(&self, reply: &[u8]) -> Result<Vec<u8>> {
        let pairing = read(reply, 4, "transient M4")?;
        let session = self.srp.as_ref().context("transient M4 before M3")?;
        session
            .verify_server(pairing.value(PROOF).unwrap_or_default())
            .map_err(|e| at("transient M4", e))?;
        Ok(session.session_key()?.to_vec())
    }

    /// Take M2 and the code off the receiver's screen, and produce M3.
    ///
    /// This is where a wrong code is normally found, but not always: SRP lets the
    /// receiver hand back its own proof whatever the password, so the answer
    /// arrives here and is only checked one step later in [`PairSetup::m5`].
    pub fn m3(&mut self, reply: &[u8], code: &str) -> Result<Vec<u8>> {
        let pairing = read(reply, 2, "pair-setup M2")?;
        let salt = pairing
            .value(tlv::SALT)
            .context("pair-setup M2 carried no salt")?
            .to_vec();
        let theirs = pairing
            .value(PUBLIC_KEY)
            .context("pair-setup M2 carried no public key")?
            .to_vec();

        let mut session = Srp::start(&self.seed);
        session
            .exchange(&salt, &theirs, code)
            .map_err(|e| at("pair-setup M2", e))?;
        let proof = session.client_proof()?.to_vec();
        let public = session.public();
        self.srp = Some(session);

        let mut request = Tlv8::new();
        request.add(SEQUENCE, &[3]).add(PUBLIC_KEY, &public).add(PROOF, &proof);
        Ok(request.encoded())
    }

    /// Check the receiver's proof against the code, then produce M5.
    pub fn m5(&mut self, reply: &[u8], name: &str) -> Result<Vec<u8>> {
        let pairing = read(reply, 4, "pair-setup M4")?;
        let session = self.srp.as_ref().context("pair-setup M4 before M3")?;
        session
            .verify_server(pairing.value(PROOF).unwrap_or_default())
            .map_err(|e| at("pair-setup M4", e))?;

        let shared = session.session_key()?;
        let sign_key = derive_key(CONTROLLER_SIGN_SALT, CONTROLLER_SIGN_INFO, shared);
        let encrypt_key = derive_key(ENCRYPT_SALT, ENCRYPT_INFO, shared);
        self.encrypt_key = Some(encrypt_key);

        let signed = [sign_key.as_slice(), &self.pairing_id, &self.identity].concat();
        let mut payload = Tlv8::new();
        payload
            .add(IDENTIFIER, &self.pairing_id)
            .add(PUBLIC_KEY, &self.identity)
            .add(SIGNATURE, &nacl::ed25519_sign(&self.seed, &signed))
            .add(NAME, &opack_name(name));

        let mut request = Tlv8::new();
        request
            .add(SEQUENCE, &[5])
            .add(ENCRYPTED_DATA, &chacha::seal_labelled(&encrypt_key, b"PS-Msg05", &payload.encoded()));
        Ok(request.encoded())
    }

    /// Open M6, read the receiver's identity out of it and keep both.
    pub fn credentials(&self, reply: &[u8]) -> Result<Credentials> {
        let pairing = read(reply, 6, "pair-setup M6")?;
        let encrypt_key = self
            .encrypt_key
            .context("pair-setup M6 before the keys were derived")?;
        let opened = chacha::open_labelled(
            &encrypt_key,
            b"PS-Msg06",
            pairing.value(ENCRYPTED_DATA).unwrap_or_default(),
        )
        .map_err(|e| at("pair-setup M6", e))?;
        let identity = Tlv8::decode(&opened).map_err(|e| at("pair-setup M6", e))?;

        let theirs = identity
            .value(PUBLIC_KEY)
            .context("pair-setup M6 named no public key")?;
        // The receiver signs its own identifier and key with the identity it is
        // asking us to store, so this is the check that the M6 key is not just a
        // claim.
        let atv_id = identity
            .value(IDENTIFIER)
            .context("pair-setup M6 named no identifier")?
            .to_vec();
        let signature: [u8; 64] = identity
            .value(SIGNATURE)
            .context("pair-setup M6 carried no signature")?
            .try_into()
            .map_err(|_| anyhow::anyhow!("pair-setup M6 signature is not 64 bytes"))?;

        let shared = self
            .srp
            .as_ref()
            .context("pair-setup M6 before M3")?
            .session_key()?;
        let accessory_key = derive_key(ACCESSORY_SIGN_SALT, ACCESSORY_SIGN_INFO, shared);
        let signed = [&accessory_key[..], &atv_id, theirs].concat();
        let ltpk: [u8; 32] = theirs
            .try_into()
            .map_err(|_| anyhow::anyhow!("pair-setup M6 key is not 32 bytes"))?;
        if !nacl::ed25519_verify(&ltpk, &signed, &signature) {
            bail!("the receiver's M6 signature did not verify against the key it sent");
        }

        Ok(Credentials {
            ltsk: self.seed,
            ltpk,
            atv_id,
            client_id: self.pairing_id.clone(),
            password: None,
        })
    }
}

/// Name the step an error came from, in the message rather than above it.
///
/// A context adds a cause the way `anyhow` means it, but the UI prints the
/// outermost message only, so `.context("pair-setup M4")` would show the user
/// a step number and hide "the pairing code is wrong".
fn at(step: &str, e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{step}: {:#}", e)
}

/// Decode a pairing reply and refuse it if the receiver answered with an error
/// instead of the step we asked for.
fn read(reply: &[u8], want: u8, what: &str) -> Result<Tlv8> {
    let pairing = Tlv8::decode(reply).map_err(|e| at(what, e))?;
    if let Some(code) = pairing.error() {
        let wait = pairing
            .value(tlv::BACK_OFF)
            .filter(|seconds| seconds.len() == 1)
            .map(|seconds| format!(", wait {} seconds", seconds[0]))
            .unwrap_or_default();
        bail!("{what}: {}{wait}", tlv::error_name(code));
    }
    let sequence = pairing.sequence().unwrap_or(want);
    if sequence != want {
        bail!("{what} answered step {sequence} instead");
    }
    Ok(pairing)
}

/// OPACK, which is what the pairing spec uses for the name a receiver shows for
/// us: a one-entry dictionary of two short strings.
fn opack_name(name: &str) -> Vec<u8> {
    let mut packed = vec![0xE1];
    packed.extend(opack_string("name"));
    packed.extend(opack_string(name));
    packed
}

fn opack_string(text: &str) -> Vec<u8> {
    let encoded = text.as_bytes();
    let mut packed = match encoded.len() {
        0..=0x20 => vec![0x40 + encoded.len() as u8],
        0x21..=0xFF => vec![0x61, encoded.len() as u8],
        length => {
            let mut header = vec![0x62];
            header.extend_from_slice(&(length as u16).to_le_bytes());
            header
        }
    };
    packed.extend_from_slice(encoded);
    packed
}

/// A v4 UUID as the pairing identifier, because a receiver lists paired devices
/// by it and two senders with the same id would overwrite each other.
fn uuid4() -> String {
    let mut raw = rand::random::<[u8; 16]>();
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let hex = raw
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [0xA1; 32];
    const PAIRING_ID: &str = "2e4c7a31-9b7d-4e5f-8a10-bcdef0123456";
    const CODE: &str = "2271";
    const NAME_TEXT: &str = "AeroSend";
    const RECEIVER_ID: &str = "5d797fd3-3538-427e-a47b-a32fc6cf3a6a";

    fn bytes(text: &str) -> Vec<u8> {
        text.chars()
            .collect::<Vec<_>>()
            .chunks(2)
            .map(|pair| u8::from_str_radix(&pair.iter().collect::<String>(), 16).unwrap())
            .collect()
    }

    // Recorded from an independent implementation of the same handshake, with the
    // salt and the receiver's SRP private fixed so the run is reproducible.
    const M2: &str = "06010202100102030405060708090a0b0c0d0e0f1003ff98d3dfb39d6587c05d\
                        fe5eb2a8c6f03dc23dfb705e18f9545eebee6ee0697898387e25271b098a7e42\
                        b46b32f7f7ed6c71ec31a5f0467d7d4a6fb65d248c4fa148674ec28feb7551bb\
                        3f1cfe564922006c513771c46855e02977c38f36aeab776909d169abea07e9c5\
                        9663a7542ccfa895d1c5208d2b898d478033fc697742c6086bcba82c7f985d0c\
                        a972457381295762c361adc72e24eaa86efe39378b032fafc2456afacc6442bd\
                        d445ae740c2ba5c77e24691f5a571154f21122994c87e4f5c7cfb3d7a5037abf\
                        b51f34b946888812eb45f2e912a552b35661c83025c43ff58e6d4408f139e1eb\
                        75cd374b4a31837ab6d2ab3e07b6077c68d1a79ce91e0381df65d226afda541c\
                        887fa4ec3c724c1a9633efbd08992ee25b8f13f839f0fc78ee08dfdcba5ef9a0\
                        c2d6ca54912fd2ec2d817e8c46f1036882fbbb234c77be07db67bbb52da8f88b\
                        557526fdca027d0771d8fc90e5b1b3d06e46ef157639ee9f16368ad1e2752b505d966d92242502aa6499d64d09678389ffa03e36e639345740";
    const M3: &str = "06010303ff6a469542332f25309f2f010eb487e24b38b3ffee516ae3eca5875c\
                        f172679a031153a5ea9708cb38976975c5bf1e755c2520420456eb18cdf23035\
                        9505fe98df4c80a0630f305d91b94e817662309bc06775583f5f3dca55498207\
                        5a6f6f4d87aaaec1e562b58e74c7e80ed13a0922f1a02b54f9c90bf6acf7e835\
                        04122f7327dcc9633acff4f50bbea563ff687cab70fa211e873355fdc4b19614\
                        add2e18556a39542217d863e0b0e230bcfe72d4e91eb4fb1556371dda22a95a6\
                        ddc9e9ae8c515956233fcd4d315e09b8040fb85c85bd97e75d5f4456af0242f5\
                        811b7c4ae695dbf5b5e0166fe51ba62eb037bda35356bb7c8fa0f2a031390301\
                        f110ffc0038105ff319681b414c8b0c6e554dacf2142a230bf3726f3c070b97d\
                        3ba979726fc34983f8e577487f4e1f22018c32e5e684de3ec0c178378166f974\
                        7f8a2e1bd0cb1de93932157883d2bb79b1f9a366e74bdd819fbb5251b923b865\
                        e21f9b7048b04e6442c31805fd3a9d1041bd2afebb2dc12ddbc330e4f8f6b678\
                        ebe0ec54a9272f0440c02c4314728d816f0f0e9f716fb22dcd122285b6619c5a\
                        ef958ee6d92ef293211adb086e6fc65ff0bd0fadf8a59bbd690f5f2f8b109e62f3fc4fac533cd8d750";
    const M4: &str = "0440cf19bd4820db8e962dd74b978865af99ec3da25e5588f1814da83bda79b3\
                        36b680dc4ec56c34954b11c0a7718a58a79da91c1bb4c2e2e3af53aefae301392ef5060104";
    const M5: &str = "06010505ab83093b3b8d5970a38914dd774651890a29357a914c0ffe9ac430a9\
                        ef7fbabc7a7643b5857a1c89488052cdee4d6177ddc6c9e0130c87130de704db\
                        3bdb5e1e60b052f13987d19ddcaebbabbbc515194341de30d9012f25263d7cd6\
                        2d2e6d7e1efcacc9e644aad69e93a2c6bf77e4a023352fbaacd449b118e2140e\
                        e04d1d2018ce37db8bf5c254abe3cc59c4e883fe51bdbd07f99a3ac877218dca294e6803181ee4ee525adccc064b744c";
    const M6: &str = "060106059abdd09e3e54571bb268aa42361349041f1622b31b95811499b33540\
                        2b357b225170b795f684cd5b075d0993a75f228d2b09d8cacc2d49b92dc4c1d5\
                        67e0d94e5ef5e1e89ad87b72a4814043402aea8a9016a97aa232eda1bb58d608\
                        b550d578298c88502930cd05d70c18b9505e64a78a49074122d9dcf61023ba1cfdcdbf7e785661bc7112f2a4ae41cd63b5c1be72b0a4e49614bef5b817b4dc";
    const RECEIVER_LTPK: &str = "0b47823e71095dd59be78ac271c576ef389f87b64561ab07cf9a4ebcd02d2041";

    const TRANSIENT_M1: &str = "000100060101130110";
    const TRANSIENT_M2: &str = concat!(
        "06010202100102030405060708090a0b0c0d0e0f1003ff585370afca4edbf782a6446aff1cb81363d4a934c1efbdfdcc8a9b",
        "16bf6a0c22bc5196787192053a32d568c07192a6c7a7f1a3134d7aabe34ceb3fdf6b783cc1f83275d037c2e357699109bd0a",
        "b432eac72a77d73b575690574aec028e21c2c720221dff805c3bc721e91021c4c20aa18b50ef1d38bfdc773adc2e658bf0ac",
        "82ec3d5c698cfcd5ef326fafcc194d796a402e7b662094a9b4b9bd55b118d62f54f07a9901fb6b98d61f797a2f972a13917f",
        "66e5c158a9d64ac3c1dc91924d8675ac198f645493fe328c2ec1bbed9a1c0b80b972e11c7589d2f2bcece2413f34ed6d1412",
        "350f8abc3be4491cd0c06c86db6473545cde44bafe6114291ab5db250381f1ceef7edc5985673a516bb14753537780b05ad6",
        "f1729bdb4309e3c2a6a2959d37adb36a8fac23bf920b1b0c11f7eca7e04fa0e6660692b0d7ae2b5b331253344e692c33c7da",
        "7c99f769693f342a446ab9ceee61de09c3b34ba431e25ddc2e48dc6c7e6181d60e8c12ae510d6f344064f6c41bd11c5f0b17",
        "8f5a2a29e05d6480ba",
    );
    const TRANSIENT_M3: &str = concat!(
        "06010303ff6a469542332f25309f2f010eb487e24b38b3ffee516ae3eca5875cf172679a031153a5ea9708cb38976975c5bf",
        "1e755c2520420456eb18cdf230359505fe98df4c80a0630f305d91b94e817662309bc06775583f5f3dca554982075a6f6f4d",
        "87aaaec1e562b58e74c7e80ed13a0922f1a02b54f9c90bf6acf7e83504122f7327dcc9633acff4f50bbea563ff687cab70fa",
        "211e873355fdc4b19614add2e18556a39542217d863e0b0e230bcfe72d4e91eb4fb1556371dda22a95a6ddc9e9ae8c515956",
        "233fcd4d315e09b8040fb85c85bd97e75d5f4456af0242f5811b7c4ae695dbf5b5e0166fe51ba62eb037bda35356bb7c8fa0",
        "f2a031390301f110ffc0038105ff319681b414c8b0c6e554dacf2142a230bf3726f3c070b97d3ba979726fc34983f8e57748",
        "7f4e1f22018c32e5e684de3ec0c178378166f9747f8a2e1bd0cb1de93932157883d2bb79b1f9a366e74bdd819fbb5251b923",
        "b865e21f9b7048b04e6442c31805fd3a9d1041bd2afebb2dc12ddbc330e4f8f6b678ebe0ec54a9272f04409866ca37aa986c",
        "8a80ad81aff411a379e97f2d879094b7b403571a7d146560e5afaa0f29884972d68782f7b92dd9c0e142ab1807fddb0d1d0e",
        "0d0d2dd8b10047",
    );
    const TRANSIENT_M4: &str = concat!(
        "0440a6531d9d86876b503d43e389c5d243243e25c9e7cb2ee4e71b813053c702c5acc00ff65f8234485fd9664c6902c306d9",
        "18ef0f18a8937cdfc6b71bf4916c3bfa060104",
    );
    const TRANSIENT_KEY: &str = concat!(
        "653831f5149ebc33ab149f55b71edad11f120f383c9fc14b32d895e226638b7906d4361bf20386dedad9c97398ee72337cfb",
        "69dc3c461886cdd2e4ea157909bd",
    );
    const TRANSIENT_CONTROL_WRITE: &str = "5cef93b0baa0c16cc4b00a1287259e0abca217b71b90698db6432d1809694225";
    const TRANSIENT_CONTROL_READ: &str = "c6d1799e178a44e125d3aee77e7b480062ebf3dfd0c3ec3994922d029c170861";

    fn pairing() -> PairSetup {
        PairSetup::with_seed(SEED, PAIRING_ID)
    }

    /// The request we send is the one the reference sender sent, so the receiver
    /// in the field has nothing to complain about that this file invented.
    #[test]
    fn a_pairing_replays_the_recorded_handshake() {
        let mut setup = pairing();
        assert_eq!(
            setup.m1(),
            bytes("000100060101"),
            "M1 is a method and a step number"
        );

        let m3 = setup.m3(&bytes(M2), CODE).expect("M2 opens");
        assert_eq!(m3, bytes(M3), "M3 carries our SRP value and proof");
        assert_eq!(
            Tlv8::decode(&m3).unwrap().value(PUBLIC_KEY).unwrap().len(),
            384,
            "the 384-byte public key survives its own chunking"
        );

        let m5 = setup.m5(&bytes(M4), NAME_TEXT).expect("M4 verifies");
        assert_eq!(m5, bytes(M5), "M5 is the sealed identity");

        let credentials = setup.credentials(&bytes(M6)).expect("M6 opens");
        assert_eq!(credentials.ltsk, SEED, "the seed stays ours");
        assert_eq!(credentials.ltpk.to_vec(), bytes(RECEIVER_LTPK));
        assert_eq!(credentials.atv_id, RECEIVER_ID.as_bytes());
        assert_eq!(credentials.client_id, PAIRING_ID.as_bytes());
    }


    /// Transient pairing is the same SRP exchange with a fixed PIN; the bytes
    /// below are the reference implementation's transcript for it.
    #[test]
    fn a_transient_pairing_replays_the_recorded_exchange() {
        let mut setup = pairing();
        assert_eq!(setup.m1_transient(), bytes(TRANSIENT_M1));

        let m3 = setup.m3(&bytes(TRANSIENT_M2), TRANSIENT_PIN).expect("M2 opens");
        assert_eq!(m3, bytes(TRANSIENT_M3));

        let key = setup.transient_key(&bytes(TRANSIENT_M4)).expect("M4 verifies");
        assert_eq!(key, bytes(TRANSIENT_KEY), "the SRP session key");
        assert_eq!(
            derive_key("Control-Salt", "Control-Write-Encryption-Key", &key).to_vec(),
            bytes(TRANSIENT_CONTROL_WRITE)
        );
        assert_eq!(
            derive_key("Control-Salt", "Control-Read-Encryption-Key", &key).to_vec(),
            bytes(TRANSIENT_CONTROL_READ)
        );
    }

    /// The proof check is the only thing between a wrong code and a pairing that
    /// looks like it worked.
    #[test]
    fn a_wrong_code_is_refused_at_the_proofs() {
        let mut setup = pairing();
        setup.m3(&bytes(M2), "1111").expect("SRP runs for any code");
        let error = setup
            .m5(&bytes(M4), NAME_TEXT)
            .expect_err("a different code cannot produce the receiver's proof");
        assert!(error.to_string().contains("proof"), "{error}");
    }

    /// A refusal is not a step, and the user has to be told which.
    #[test]
    fn a_refusal_is_reported_with_the_wait_it_asks_for() {
        let mut setup = pairing();
        let refusal = Tlv8::new()
            .add(tlv::ERROR, &[2])
            .add(tlv::BACK_OFF, &[30])
            .add(SEQUENCE, &[2])
            .encoded();
        let error = setup
            .m3(&refusal, CODE)
            .expect_err("an error is not a salt and a key");
        assert!(error.to_string().contains("pairing code is wrong"), "{error}");
        assert!(error.to_string().contains("wait 30 seconds"), "{error}");

        // And a step we did not ask for is refused too: pairing state is bound to
        // the sequence, and reading M4 as M2 would encrypt under the wrong key.
        let out_of_order = Tlv8::new().add(SEQUENCE, &[4]).add(PROOF, &[0]).encoded();
        assert!(setup
            .m3(&out_of_order, CODE)
            .expect_err("step 4 is not step 2")
            .to_string()
            .contains("step 4"));
    }

    /// Nothing may be invented here: the identifier and the name are the two
    /// fields a receiver shows the user, and OPACK has its own framing.
    #[test]
    fn the_payload_fields_are_the_recorded_ones() {
        let mut setup = pairing();
        setup.m3(&bytes(M2), CODE).unwrap();
        setup.m5(&bytes(M4), NAME_TEXT).unwrap();
        let opened = chacha::open_labelled(
            &setup.encrypt_key.unwrap(),
            b"PS-Msg05",
            &Tlv8::decode(&bytes(M5))
                .unwrap()
                .value(ENCRYPTED_DATA)
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let payload = Tlv8::decode(&opened).unwrap();
        assert_eq!(payload.value(IDENTIFIER).unwrap(), PAIRING_ID.as_bytes());
        assert_eq!(
            payload.value(PUBLIC_KEY).unwrap(),
            bytes("bc7cbcb5636375fa1d82434d466724d92377f53b980695dd49d26d0ce12205a5")
        );
        assert_eq!(payload.value(NAME).unwrap(), bytes("e1446e616d65484165726f53656e64"));

        // A name too long for the short form still has to say the same thing.
        let long = "x".repeat(100);
        assert_eq!(opack_string(&long)[0], 0x61);
        assert_eq!(opack_string(&long).len(), 102);
        assert_eq!(opack_string("name"), vec![0x44, b'n', b'a', b'm', b'e']);
    }

    /// The identifier is what a receiver lists paired devices by, so two senders
    /// on one machine must not collide, and the version bits must be set.
    #[test]
    fn a_pairing_id_is_a_version_four_uuid() {
        let id = uuid4();
        assert_eq!(id.len(), 36, "{id}");
        let parts: Vec<_> = id.split('-').map(str::len).collect();
        assert_eq!(parts, vec![8, 4, 4, 4, 12]);
        assert_eq!(&id[14..15], "4", "version 4");
        assert!("89ab".contains(&id[19..20]), "variant bits");
        assert_ne!(uuid4(), uuid4());
    }
}
