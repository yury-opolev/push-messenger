//! The browser's side of an encrypted message. The tests of the library's public part use this
//! file too, so it names nothing of this crate.

use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::rand::SystemRandom;

pub(crate) const AUTH_SECRET: [u8; 16] = [9; 16];

/// A browser with one subscription. It reads one message, because `ring` lets a private key
/// agree only once.
pub(crate) struct Browser {
    private_key: EphemeralPrivateKey,
    pub(crate) public_key: Vec<u8>,
}

/// The length of a nonce, in the form that `ring` asks for.
struct NonceLength;

impl KeyType for NonceLength {
    fn len(&self) -> usize {
        12
    }
}

impl Browser {
    pub(crate) fn new() -> Self {
        let private_key = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public_key = private_key.compute_public_key().unwrap().as_ref().to_vec();
        Self {
            private_key,
            public_key,
        }
    }

    /// Decrypts a body with the HKDF of `ring`, not with the steps of the product code. Gives
    /// back the message without its padding.
    pub(crate) fn open(self, body: &[u8]) -> Vec<u8> {
        let (salt, rest) = body.split_at(16);
        assert_eq!(rest[..5], [0, 0, 16, 0, 65], "record size and key length");
        let (server_public_key, sealed) = rest[5..].split_at(65);
        let info = [
            b"WebPush: info\0".as_slice(),
            &self.public_key,
            server_public_key,
        ];
        let peer = UnparsedPublicKey::new(&ECDH_P256, server_public_key);
        let mut material = [0; 32];
        agree_ephemeral(self.private_key, &peer, |shared_secret| {
            Salt::new(HKDF_SHA256, &AUTH_SECRET)
                .extract(shared_secret)
                .expand(&info, HKDF_SHA256)
                .and_then(|output| output.fill(&mut material))
        })
        .unwrap()
        .unwrap();

        let secret = Salt::new(HKDF_SHA256, salt).extract(&material);
        let key_info = [b"Content-Encoding: aes128gcm\0".as_slice()];
        let key: UnboundKey = secret.expand(&key_info, &AES_128_GCM).unwrap().into();
        let mut nonce = [0; 12];
        secret
            .expand(&[b"Content-Encoding: nonce\0"], NonceLength)
            .unwrap()
            .fill(&mut nonce)
            .unwrap();
        let mut record = sealed.to_vec();
        let opened = LessSafeKey::new(key)
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut record,
            )
            .unwrap();
        let end = opened.iter().rposition(|byte| *byte != 0).unwrap();
        assert_eq!(opened[end], 2, "the delimiter of the last record");
        opened[..end].to_vec()
    }
}
