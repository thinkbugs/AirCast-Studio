//! SRP-6a as the pairing handshake uses it: a 3072-bit group, SHA-512, and the
//! code the receiver shows on its screen as the password.
//!
//! The byte conventions are the ones the reference implementations use, and they
//! are not the ones a reader would guess from the algorithm:
//!
//! * A number going into a hash is big-endian and **not** padded, so `H(g)` is
//!   SHA-512 of the single byte `0x05` — while the multiplier `k` hashes `g`
//!   padded to the width of `N`. The two differ on purpose.
//! * `u = H(PAD(A) | PAD(B))` is the one hash that pads, to 384 bytes.
//! * The salt is hashed as the raw bytes it arrived in, leading zeros included.
//! * `K = H(S)` and the two proofs hash the minimal form of `S`, `A` and `B`.
//!
//! None of this fails loudly. Get one of them wrong and the receiver's proof
//! simply does not match, which reads as "the code is wrong" when the code was
//! never the problem — so the tests below pin every intermediate value against
//! numbers produced by the reference library, not against this file.

use anyhow::{bail, Context, Result};
use num_bigint::BigUint;
use sha2::{Digest, Sha512};

/// The 3072-bit group from RFC 5054, which is the one the pairing spec names.
const PRIME_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
    "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
    "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05",
    "98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB",
    "9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718",
    "3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33",
    "A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7",
    "ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864",
    "D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2",
    "08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF",
);

/// The generator, and the username every receiver expects for a pairing. The
/// password is the code, typed exactly as it appears on the screen: four digits,
/// no separators.
pub const GENERATOR: u8 = 5;
pub const USERNAME: &str = "Pair-Setup";

fn prime() -> BigUint {
    BigUint::parse_bytes(PRIME_HEX.as_bytes(), 16).expect("the group is a hex literal")
}

fn sha512(parts: &[&[u8]]) -> Vec<u8> {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

/// The minimal big-endian form: no leading zeros, which is how every number in
/// this handshake reaches a hash.
fn minimal(value: &BigUint) -> Vec<u8> {
    value.to_bytes_be()
}

fn padded(value: &BigUint, width: usize) -> Vec<u8> {
    let bytes = minimal(value);
    let mut out = vec![0u8; width.saturating_sub(bytes.len())];
    out.extend_from_slice(&bytes);
    out
}

#[derive(Debug, Clone)]
struct Exchange {
    session_key: Vec<u8>,
    client_proof: Vec<u8>,
    server_proof: Vec<u8>,
}

pub struct Srp {
    n: BigUint,
    g: BigUint,
    /// `k = H(N | PAD(g))` — padded `g`, unlike `H(g)` in the proof below.
    k: BigUint,
    width: usize,
    private: BigUint,
    public: BigUint,
    exchange: Option<Exchange>,
}

impl Srp {
    /// `a` is the client's private scalar. A sender uses the same 32 random
    /// bytes for it and for its ed25519 identity key, which is what the
    /// reference client does; nothing about that is required by the protocol, it
    /// just means one random draw instead of two.
    pub fn start(a: &[u8; 32]) -> Self {
        let n = prime();
        let g = BigUint::from(GENERATOR);
        let width = n.to_bytes_be().len();
        let k = BigUint::from_bytes_be(&sha512(&[&n.to_bytes_be(), &padded(&g, width)]));
        let private = BigUint::from_bytes_be(a);
        let public = g.modpow(&private, &n);
        Self { n, g, k, width, private, public, exchange: None }
    }

    /// `A` for the wire: minimal, so a value whose top byte happens to be zero
    /// arrives 383 bytes long, and a receiver has to read it that way.
    pub fn public(&self) -> Vec<u8> {
        minimal(&self.public)
    }

    /// Take the receiver's salt and `B`, and the code off its screen, and work
    /// out the shared key plus both proofs.
    pub fn exchange(&mut self, salt: &[u8], server_public: &[u8], code: &str) -> Result<()> {
        let b = BigUint::from_bytes_be(server_public);
        if &b % &self.n == BigUint::from(0u8) {
            bail!("the receiver's SRP public key is a multiple of the group");
        }

        let x = BigUint::from_bytes_be(&sha512(&[
            salt,
            &sha512(&[USERNAME.as_bytes(), b":", code.as_bytes()]),
        ]));
        let verifier = self.g.modpow(&x, &self.n);
        let u = BigUint::from_bytes_be(&sha512(&[
            &padded(&self.public, self.width),
            &padded(&b, self.width),
        ]));
        // B - k*v can be negative, and the group has no signed representation,
        // so the subtraction is done by adding the modulus first.
        let multiplier = (&self.k * &verifier) % &self.n;
        let base = (&b + &self.n - &multiplier) % &self.n;
        let secret = base.modpow(&(&self.private + &u * &x), &self.n);
        let session_key = sha512(&[&minimal(&secret)]);

        let h_n = sha512(&[&minimal(&self.n)]);
        let h_g = sha512(&[&minimal(&self.g)]);
        let xor: Vec<u8> = h_n.iter().zip(h_g.iter()).map(|(a, b)| a ^ b).collect();
        let client_proof = sha512(&[
            &xor,
            &sha512(&[USERNAME.as_bytes()]),
            salt,
            &minimal(&self.public),
            &minimal(&b),
            &session_key,
        ]);
        let server_proof = sha512(&[&minimal(&self.public), &client_proof, &session_key]);

        self.exchange = Some(Exchange { session_key, client_proof, server_proof });
        Ok(())
    }

    pub fn client_proof(&self) -> Result<&[u8]> {
        Ok(&self
            .exchange
            .as_ref()
            .context("the exchange has not run, so there is no proof to send")?
            .client_proof)
    }

    /// The receiver's proof of the same key. This is the only step that says
    /// whether the code was right *and* whether this is really the receiver: a
    /// wrong code and an impostor both land here.
    pub fn verify_server(&self, proof: &[u8]) -> Result<()> {
        let expected = &self
            .exchange
            .as_ref()
            .context("the exchange has not run")?
            .server_proof;
        if expected.len() != proof.len() || !constant_time_equal(expected, proof) {
            bail!("the receiver's proof did not match, so the code or the receiver is wrong");
        }
        Ok(())
    }

    pub fn session_key(&self) -> Result<&[u8]> {
        Ok(&self
            .exchange
            .as_ref()
            .context("the exchange has not run, so there is no session key")?
            .session_key)
    }
}

fn constant_time_equal(a: &[u8], b: &[u8]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every value here comes from the reference library (srptools, the SRP
    // implementation the reference AirPlay client uses) run over the same fixed
    // inputs, not from this file. Recomputing them with a different reading of
    // the padding rules changes them.
    const SALT: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    const PRIVATE: [u8; 32] = [0xA1; 32];
    const CODE: &str = "2271";
    const SERVER_PUBLIC_HEX: &str = concat!(
        "98d3dfb39d6587c05dfe5eb2a8c6f03dc23dfb705e18f9545eebee6ee0697898",
        "387e25271b098a7e42b46b32f7f7ed6c71ec31a5f0467d7d4a6fb65d248c4fa1",
        "48674ec28feb7551bb3f1cfe564922006c513771c46855e02977c38f36aeab77",
        "6909d169abea07e9c59663a7542ccfa895d1c5208d2b898d478033fc697742c6",
        "086bcba82c7f985d0ca972457381295762c361adc72e24eaa86efe39378b032f",
        "afc2456afacc6442bdd445ae740c2ba5c77e24691f5a571154f21122994c87e4",
        "f5c7cfb3d7a5037abfb51f34b946888812eb45f2e912a552b35661c83025c43f",
        "f58e6d4408f139e1eb75cd374b4a31837ab6d2ab3e07b6077c68d1a79ce91edf",
        "65d226afda541c887fa4ec3c724c1a9633efbd08992ee25b8f13f839f0fc78ee",
        "08dfdcba5ef9a0c2d6ca54912fd2ec2d817e8c46f1036882fbbb234c77be07db",
        "67bbb52da8f88b557526fdca027d0771d8fc90e5b1b3d06e46ef157639ee9f16",
        "368ad1e2752b505d966d92242502aa6499d64d09678389ffa03e36e639345740",
    );

    fn hex_bytes(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn unhex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The group itself: a sender that mis-transcribed a digit would pair with
    /// nobody, and the failure would look like a wrong code.
    #[test]
    fn the_group_is_the_3072_bit_prime() {
        let n = prime();
        assert_eq!(n.to_bytes_be().len(), 384);
        let bytes = minimal(&n);
        // RFC 5054's 3072-bit group, cross-checked against srptools: the high
        // eight bytes are all ones, and the low twelve end in the CA tail.
        assert_eq!(&bytes[..8], &[0xff; 8][..]);
        assert_eq!(&bytes[8..20], &hex_bytes("C90FDAA22168C234C4C6628B")[..]);
        assert_eq!(&bytes[bytes.len() - 12..], &hex_bytes("A93AD2CAFFFFFFFFFFFFFFFF")[..]);
    }

    #[test]
    fn every_step_of_the_exchange_matches_the_reference() {
        let mut client = Srp::start(&PRIVATE);
        assert_eq!(
            unhex(&client.public()),
            concat!(
                "6a469542332f25309f2f010eb487e24b38b3ffee516ae3eca5875cf172679a03",
                "1153a5ea9708cb38976975c5bf1e755c2520420456eb18cdf230359505fe98df",
                "4c80a0630f305d91b94e817662309bc06775583f5f3dca554982075a6f6f4d87",
                "aaaec1e562b58e74c7e80ed13a0922f1a02b54f9c90bf6acf7e83504122f7327",
                "dcc9633acff4f50bbea563ff687cab70fa211e873355fdc4b19614add2e18556",
                "a39542217d863e0b0e230bcfe72d4e91eb4fb1556371dda22a95a6ddc9e9ae8c",
                "515956233fcd4d315e09b8040fb85c85bd97e75d5f4456af0242f5811b7c4ae6",
                "95dbf5b5e0166fe51ba62eb037bda35356bb7c8fa0f2a031390301f110ffc005",
                "ff319681b414c8b0c6e554dacf2142a230bf3726f3c070b97d3ba979726fc349",
                "83f8e577487f4e1f22018c32e5e684de3ec0c178378166f9747f8a2e1bd0cb1d",
                "e93932157883d2bb79b1f9a366e74bdd819fbb5251b923b865e21f9b7048b04e",
                "6442c31805fd3a9d1041bd2afebb2dc12ddbc330e4f8f6b678ebe0ec54a9272f",
            ),
            "A is g^a mod N, published un-padded"
        );

        client
            .exchange(&SALT, &hex_bytes(SERVER_PUBLIC_HEX), CODE)
            .expect("the exchange runs");
        assert_eq!(
            unhex(client.session_key().unwrap()),
            concat!(
                "56d33ea913739fee212f683e422b961534e8f8c31d082ae3ec7f3b1cb054cdeb",
                "8e58bd33a17db5ad979f672b365410c7318f0990eea12d42b61ed10138875c4f",
            ),
            "K = H(S) over the minimal S"
        );
        assert_eq!(
            unhex(client.client_proof().unwrap()),
            concat!(
                "c02c4314728d816f0f0e9f716fb22dcd122285b6619c5aef958ee6d92ef29321",
                "1adb086e6fc65ff0bd0fadf8a59bbd690f5f2f8b109e62f3fc4fac533cd8d750",
            ),
            "M1 = H(H(N) xor H(g) | H(I) | s | A | B | K)"
        );
        // The receiver's own proof, which is what says the code was right.
        let expected = hex_bytes(concat!(
            "cf19bd4820db8e962dd74b978865af99ec3da25e5588f1814da83bda79b336b6",
            "80dc4ec56c34954b11c0a7718a58a79da91c1bb4c2e2e3af53aefae301392ef5",
        ));
        client.verify_server(&expected).expect("the reference proof verifies");
    }

    /// A wrong code changes the key, so the receiver's proof stops matching —
    /// and a receiver that never had the code cannot fake its way past this.
    #[test]
    fn a_wrong_code_is_found_at_the_receivers_proof() {
        let mut client = Srp::start(&PRIVATE);
        let server_public = hex_bytes(SERVER_PUBLIC_HEX);
        client.exchange(&SALT, &server_public, "1111").unwrap();
        let expected = client.client_proof().unwrap().to_vec();
        let mut good = Srp::start(&PRIVATE);
        good.exchange(&SALT, &server_public, CODE).unwrap();
        assert_ne!(expected, good.client_proof().unwrap().to_vec(), "the proof depends on the code");
        let error = good
            .verify_server(&hex_bytes(SERVER_PUBLIC_HEX))
            .expect_err("an arbitrary value is not the receiver's proof");
        assert!(error.to_string().contains("code or the receiver"), "{error}");
    }

    #[test]
    fn a_degenerate_public_key_is_refused() {
        let mut client = Srp::start(&PRIVATE);
        let zero = minimal(&(&prime() * BigUint::from(2u8)));
        let error = client
            .exchange(&SALT, &zero, CODE)
            .expect_err("B = 0 mod N is not a public key");
        assert!(error.to_string().contains("multiple of the group"), "{error}");
    }
}
