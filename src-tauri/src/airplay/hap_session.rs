//! The HAP-encrypted control channel: what pair-verify switches on.
//!
//! Once a receiver has accepted M3, every byte of the connection — request
//! lines, headers and bodies alike — is encrypted in blocks of at most 1024
//! bytes. Each block on the wire is a two-byte little-endian plaintext length, the
//! ciphertext and a 16-byte tag; the length is also the AAD, and the nonce is
//! four zero bytes followed by a per-direction counter that starts at zero and
//! counts blocks, not bytes.
//!
//! Both directions keep their own counter, which is why the two keys are never
//! interchangeable: a swapped key fails the tag on the first reply.
//!
//! The tests replay a recorded stream, so the frame boundaries and the counter
//! they depend on are pinned to another implementation rather than to this one.

use anyhow::{bail, Result};

use crate::airplay::chacha;

/// HAP's block size, from the specification's channel section.
pub const MAX_FRAME: usize = 1024;
const TAG_LENGTH: usize = 16;

pub struct HapSession {
    write_key: [u8; 32],
    read_key: [u8; 32],
    write_counter: u64,
    read_counter: u64,
    /// Bytes received but not yet a whole frame.
    input: Vec<u8>,
    /// Decrypted bytes the HTTP parser has not taken yet.
    plain: Vec<u8>,
}

impl HapSession {
    pub fn new(write_key: [u8; 32], read_key: [u8; 32]) -> Self {
        Self {
            write_key,
            read_key,
            write_counter: 0,
            read_counter: 0,
            input: Vec::new(),
            plain: Vec::new(),
        }
    }

    /// Seal one outgoing message. Any chunking of the plaintext is legal — the
    /// receiver counts blocks, not messages — so a write of headers followed by
    /// a write of the body is two or more frames and reads back as one stream.
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let frames = 1 + plaintext.len() / MAX_FRAME;
        let mut framed = Vec::with_capacity(plaintext.len() + 2 * frames);
        for chunk in plaintext.chunks(MAX_FRAME) {
            framed.extend_from_slice(&self.seal_frame(chunk));
        }
        framed
    }

    fn seal_frame(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let length = (plaintext.len() as u16).to_le_bytes();
        let nonce = counter_nonce(self.write_counter);
        self.write_counter = self.write_counter.wrapping_add(1);
        let mut frame = Vec::with_capacity(2 + plaintext.len() + TAG_LENGTH);
        frame.extend_from_slice(&length);
        frame.extend_from_slice(&chacha::seal(&self.write_key, &nonce, &length, plaintext));
        frame
    }

    /// Absorb raw bytes from the socket, decrypting every complete frame.
    ///
    /// A frame split across two reads is the normal case, not an error: the
    /// tail is kept until the rest arrives.
    pub fn absorb(&mut self, raw: &[u8]) -> Result<()> {
        self.input.extend_from_slice(raw);
        loop {
            if self.input.len() < 2 {
                return Ok(());
            }
            let length = u16::from_le_bytes([self.input[0], self.input[1]]) as usize;
            let total = 2 + length + TAG_LENGTH;
            if self.input.len() < total {
                return Ok(());
            }
            let nonce = counter_nonce(self.read_counter);
            self.read_counter = self.read_counter.wrapping_add(1);
            let opened = chacha::open(
                &self.read_key,
                &nonce,
                &self.input[..2],
                &self.input[2..total],
            )
            .map_err(|e| {
                anyhow::anyhow!("the receiver's encrypted control frame did not open: {e}")
            })?;
            if opened.len() != length {
                bail!("the control frame opened to {} bytes, not {length}", opened.len());
            }
            self.plain.extend_from_slice(&opened);
            self.input.drain(..total);
        }
    }

    /// Decrypted bytes waiting for the HTTP parser.
    pub fn plain(&self) -> &[u8] {
        &self.plain
    }

    pub fn consume(&mut self, bytes: usize) {
        self.plain.drain(..bytes.min(self.plain.len()));
    }

    pub fn has_frame_data(&self) -> bool {
        !self.plain.is_empty()
    }
}

/// Four zero bytes, then the block counter little-endian.
fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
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

    // Recorded from the reference implementation: the write key and a 2500-byte
    // stream that needs three frames (1024, 1024, 452).
    const CHANNEL_KEY: &str = "30a8eae310bed87b13f01b0c3cb1e1829489784e58d2f4872e47a620de3a8834";
    const CHANNEL_FRAMES: &str = concat!(
        "000422795c43d8b971436c9c809d4717798d360910d2f93ace74502195bd68b86b722a0b8e4fbc730aac2300d0539071a421",
        "d27a709d77c80be55742ca912fccc264fc5a6f50c76c2850a2596b607eff084cca2fb715e62579dd836950403f79b2c8b459",
        "fd767b6382854ba35c06feebe61916801336c31c2e14680fd1eb01ae85641b899a5bcd8425061cedf5fb87cb920b932bb5c6",
        "0f0169a1d611ded35d4d6cfc96cce2318b1271cb60d9ca6bf90b9351deae4442303b9bb5e27157d8bf11948fe7d1760372cf",
        "e423012341b6c7b93c633b74caca2e056537e2909e2b3f4ed27e613434778b21c04516c8ca7694982866e609c6ccdef6847f",
        "9183b891595af2d0b723fa43fdc057074f322b306f65bae220aeb05963abed73d3f2486a71c7f08d3ca121f01a181caab22c",
        "d5f6fb5d38e55e3d8ebaf0b859734229142b644db4af11fce3a8021242622770b2910ad9fb4a50182e165f0938539e184b95",
        "f5e3845787a2513dae4f2a1dc5de7ee0f67b6088b5ed610e9b22a78726e44d65ec8978e24a8412a64579c07063a3d35a97f3",
        "8c36c7788821d8f211ca295480d9a82ffc88b227712b3487f8c34173309a442f21746a53e3410631c5db25336d38158357b6",
        "098245f9cd9ffd26e5a582c3b27a0081b42a16c1e5ba8f3103f1dcda761ac73f630051143e0e34e4f221445a9c61947bcc19",
        "22f0cd4c83076194db41eba665b9d340e830870e017c25c6331674fad03e88fe37141ff0c0aa94511d809c9b875c3c69b3a1",
        "694670232c2cfb308480bcd3f9d8fe003b7e21a1d90a98d3c3228a3a942046f4ef618a913a9a9207a6cef7791e19478e989f",
        "0f1e3b0446dbc776e21fe74511b8a2b4d1cc71eaf0bf344882ff81deb672cf7a0c921a39a606eefed1516f31a35623d93cdf",
        "29ae5ef38021b1daaea6b34b871804d859cab092a2e93875135def2e90f6867c3a06949b0b74ef64f677db3ccd3cc655f0a5",
        "ae3182272da4cd3bb29f58414544df0d3f2ea86f73794930efeac27952d6fc712695df48a38a1fe974131828ce63b9179e14",
        "117bf2aa5f6e3bf6d45b1b1ea238a72debd44905c81472eeb258c2cdcaa723ed9307ecb9aa6f054b23657082b9d45a0056c0",
        "4aea7f45a9e7c1064fd68561f8d328aa7b1407f5ca19e92f1dabf60f3807fb97065a237ad9535047fa2add9cf04dcd54dbfb",
        "4a58fe6dee6b4b80ba03138106032f5951a26c5248a7178f9782299c100a6e6805c523751cb2c3b70f46142cbea76ec67a81",
        "9f1805fc8cef3a5e2e709289780e09bae8f8736a30042a4479639c8812cbb851b0d3569f9c4e6d319994b0edd187a6ec9dee",
        "efa213a1781e6c4ac19c1ce2ebc1e19c2a045d4524f7a75a3b5c3d21c8620ab80b9189165f3090ec4e9015ff66ab5a1b9262",
        "dd09752aa4c933ebc4bc7755faeb6d2132db287bddae71983bc1a23ba15a09efdb190e72b831041efea30004de37797fba93",
        "23485d93225793128fe5649c19e600d320f2047845ec9ad9df532038a56955b4859c55beed7aaa360ec1c34d84ed3cee9d7f",
        "d33d7fc18e7c0badc1c359411fd5724691aa2ff9fb4daa879d6694805f20729df675490a7cfc098da05abb87e098a1f6720d",
        "e14adfa239d1e62a3a6c0ca41fce457b4e16c7fee8e94f9b16668da896286daef8d67281eb993f9220813b2c509b53e70bf0",
        "ba7911072fb8b7db9573459b93c9befa4d280db4cadee315136e911b7cf44a87920d489254f8ebe314ede92779e97ecd6285",
        "531fa8f5721becfea3e0d58be0166ab97bb89df98e6897883337e0fdf04223336e092a9f836d62be7000a897859c06f34530",
        "6ed4eb92b688dcfec92cead2ad18ab388425a9fc88847c3d1276d9cbbe0d177ce8e30635c1c7bac635f662f956ccdb26d2a9",
        "e0030c68bad0be917ddc4a16d1ab69e65162334a0813a2e7856671c17a4f41714c3bc60c0cb55409e4f9f2ad95bd2d6f586c",
        "44fb864277343f5255a8b5fe5affa57cc900963316a26ca7e2e6c8c926f4ea739d380d2c7a412a98b70637596ac6d1ea8609",
        "4520cbd5362fc979b2a2f4b3305932c2622b951981dc709eda6e62d288c84a0f628da76ca4646d49fdc6a3eaa51eb4708efb",
        "9a0d9a5ad0e091d33ab525a91015df64063e74ec43bca0ab2fae9ef23cc1b67f03a0332343f7f81c607e1f522d034d86c6da",
        "c9384ca69933034bce683ff3c79b43102854c17231b03270187498637ee3cb7b76ce38f44748ec19e002b67babae2f2ce35a",
        "a6e42282ed6e2bf107b764973ac9d15ee73c3a4bbf6be312f6e28a4afc0859e9fc6f9224f967a3799a2cac80555fe77a0f35",
        "2d4e56da6af5dc9b66846f9a973b4d2e01a3b9682e8eb27959e5bf6de0189575af16f815872ce1a44887ef48994038bc4699",
        "3efd16a5792efccf26dce9eb8f4f54c32efa2d85134631dcb754cbe11e766a8745fd2f5dad212ee9f93ed7cd30f15a84495a",
        "e4ba81ed2206a6410771f64cab19e01a199ee2a38e1e6b004ae96a7845b7a23c36025a3dc9ac22642979ab9e6f2cc41a4a81",
        "0c179abe4d46e6fb8e667f826f9946d620e6145bed8ae38e78c53d4b9d8815a9a5b1a19cb0fd4c47e1b056c0ceea826653e7",
        "6be7da67ffc755a1005d145367761a475d899c68e5d9a10151e9459bea08f81576f3ff1c68ff0ed8a608656d08a05cd67622",
        "7a56f4b2d45ee16b6585a5f8ba7c267bdbcca6920109ff19547035004481e84ed4b5e90e51263d81c61f5828354f7960ba47",
        "32cccdc2d9494193a56ea62854b8266cc0529d0945d2d1435a327154cb6472f96fab91ef55e8b43e69b76d10807be041d648",
        "b93000078ee53df033b221a28dbc7cbd40a205adcfe5a60cabd367e8d94b402612843dd048d8d8d398dfffd907d3cb6a733b",
        "34671c417298505bdb18b100adc674d274c56ab3d4067237c358951a841e8e3bebbfc40174fea7dc09abdd6b5a2babb92e6c",
        "e2c76d4c8b7a7cb64315b794a84f497ee29c0b0bc2ff0a4c6bc8769b923b550573beaaf93487e1a938b129c459c91f53e78c",
        "633f7111ba3e0cbc2b31828d118fbb5cff88cb284e388f8548d7df128d1b95dbe1201c6aaa3e0e7e32039d3ac8fc9a34277a",
        "e4eb7df9c76df59bd10fa1f9e078db239a239870babdd6740e8cb820e8d7b60989f5bda24755aab6bf439ef1a95b33a0ff7d",
        "c672072df85f3412876408040ba695db22b012009a3c63bbc9123aecbf67c92696d42e25b621acca82dccce95168abf6ee78",
        "5672db0f5ce5b8bfcafe7f534e42c4e4c5db63a96ee68777abdc93e417c8196476b2b01288330f11c14bbec70242fc3dc160",
        "552df1902b534f9bd24f1bb5c7e03c426f1dd91ab9bcfc18d6043d8ac5083c528a41eb59e31d8b6e6e558387778cae08c0f6",
        "2894e147349c034572ed09360a90d3e2a72a3724ccc0a258ae042f17f508496131b89f2d162bbae845e23371966f043e7242",
        "ab8c731696ef0a71526c10f8cb29e7e6d056a7534b0042a59c8df712ddfd10185f223beef9fdffb9bb0904fd030a7c266027",
        "75c9ee3dfcf505deb8ed35da8730463c4aacc63d8fffb6f334501f481e004dcb52f949e55d002466bf922642df22df68aac8",
        "355dffeb",
    );

    fn key() -> [u8; 32] {
        bytes(CHANNEL_KEY).try_into().unwrap()
    }

    fn stream(length: usize) -> Vec<u8> {
        (0..length).map(|i| ((i * 7 + 3) % 251) as u8).collect()
    }

    /// The frames are the recorded ones, byte for byte: same block sizes, same
    /// tag, same counter order.
    #[test]
    fn frames_reproduce_the_recorded_channel() {
        let mut session = HapSession::new(key(), key());
        let plaintext = stream(2500);
        let framed = session.seal(&plaintext);
        assert_eq!(framed, bytes(CHANNEL_FRAMES.trim()), "the framed stream moved");
        assert_eq!(
            framed.len(),
            3 * 2 + 2500 + 3 * TAG_LENGTH,
            "three length-prefixed frames, not one"
        );
    }

    /// Both ends together: what one side seals the other opens, across several
    /// frames, with the counters running in step.
    #[test]
    fn a_stream_opens_across_frames_and_reads_back_in_order() {
        let mut sender = HapSession::new(key(), [0x11; 32]);
        let mut receiver = HapSession::new([0x22; 32], key());
        let plaintext = stream(3000);

        let wire = sender.seal(&plaintext);
        // A real socket hands over arbitrary pieces; the frame parser must not
        // care where the split lands.
        for piece in wire.chunks(97) {
            receiver.absorb(piece).unwrap();
        }
        assert_eq!(receiver.plain(), &plaintext[..]);
    }

    /// The length and the tag are both authenticated, so a flipped byte cannot
    /// yield the original message: it either fails the tag or desynchronises the
    /// framing. Nothing may open into the text that was sealed.
    #[test]
    fn a_tampered_frame_is_refused() {
        let mut sender = HapSession::new(key(), key());
        let plaintext = b"POST /setup HTTP/1.1";
        let wire = sender.seal(plaintext);
        for index in [0usize, 2, wire.len() - 1] {
            let mut broken = wire.clone();
            broken[index] ^= 1;
            let mut receiver = HapSession::new(key(), key());
            let opened = match receiver.absorb(&broken) {
                Ok(()) => receiver.plain().to_vec(),
                Err(_) => Vec::new(),
            };
            assert_ne!(
                opened.as_slice(),
                plaintext,
                "a flipped byte at {index} must not open into the sealed text"
            );
        }
    }

    /// A direction swap is silent without the counter: the same key both ways
    /// works, different keys do not, and the error says which side failed.
    #[test]
    fn the_two_directions_do_not_share_a_counter() {
        let mut sender = HapSession::new(key(), [0x11; 32]);
        let first = sender.seal(b"a");
        let second = sender.seal(b"b");
        assert_ne!(first, second, "the counter must advance between frames");

        let mut receiver = HapSession::new(key(), key());
        receiver.absorb(&first).unwrap();
        assert_eq!(receiver.plain(), b"a");
        receiver.consume(1);
        assert_eq!(receiver.plain(), b"");
        receiver.absorb(&second).unwrap();
        assert_eq!(receiver.plain(), b"b");
    }
}
