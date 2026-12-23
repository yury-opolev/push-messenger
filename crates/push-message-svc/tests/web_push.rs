//! Web Push through the public parts of the library, with this test as the browser.

use push_message_svc::web_push::encrypt::{MAX_MESSAGE_BYTES, SubscriberKeys, seal};
use push_message_svc::web_push::endpoint::{Endpoint, PushService, Services};
use push_message_svc::web_push::send::{Message, Outcome, PushClient, Topic};
use push_message_svc::web_push::vapid::Vapid;
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use tokio::time::Instant;

const AUTH_SECRET: [u8; 16] = [9; 16];

/// A browser with one subscription. It reads one message, because `ring` lets a private key
/// agree only once.
struct Browser {
    private_key: EphemeralPrivateKey,
    public_key: Vec<u8>,
}

/// The length of a nonce, in the form that `ring` asks for.
struct NonceLength;

impl KeyType for NonceLength {
    fn len(&self) -> usize {
        12
    }
}

impl Browser {
    fn new() -> Self {
        let private_key = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public_key = private_key.compute_public_key().unwrap().as_ref().to_vec();
        Self {
            private_key,
            public_key,
        }
    }

    fn keys(&self) -> SubscriberKeys {
        SubscriberKeys::new(&self.public_key, &AUTH_SECRET).unwrap()
    }

    /// Decrypts a body with the HKDF of `ring`, not with the steps of the product code. Gives
    /// back the message without its padding.
    fn open(self, body: &[u8]) -> Vec<u8> {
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

#[test]
fn the_browser_reads_what_the_server_sealed() {
    let browser = Browser::new();

    let body = seal(b"somebody calls", &browser.keys()).unwrap();

    assert_eq!(browser.open(&body), b"somebody calls");
}

#[test]
fn every_message_has_the_same_size() {
    let keys = Browser::new().keys();
    // Header, message with padding, delimiter and tag.
    let expected = 86 + MAX_MESSAGE_BYTES + 1 + 16;

    for length in [0, 1, 150, MAX_MESSAGE_BYTES] {
        let body = seal(&vec![b'a'; length], &keys).unwrap();
        assert_eq!(body.len(), expected, "a message of {length} bytes");
    }
}

#[test]
fn each_message_has_its_own_salt_and_key() {
    let keys = Browser::new().keys();

    let first = seal(b"the same words", &keys).unwrap();
    let second = seal(b"the same words", &keys).unwrap();

    assert_ne!(first[..16], second[..16], "the salt");
    assert_ne!(first[21..86], second[21..86], "the public key");
    assert_ne!(first[86..], second[86..], "the sealed record");
}

fn vapid() -> Vapid {
    let random = SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
    Vapid::new(key.as_ref(), "https://example.com").unwrap()
}

/// The client as the service will make it. Nothing leaves this machine, because the deadline
/// has passed.
#[tokio::test]
async fn the_client_sends_nothing_after_the_deadline() {
    let client = PushClient::new(vapid()).unwrap();
    let services = Services::new([PushService::Google]);
    let endpoint = Endpoint::parse("https://fcm.googleapis.com/fcm/send/x", &services).unwrap();
    let topic = Topic::new("q83vEjRWeJCrze8SNFZ4kA").unwrap();
    let now = Instant::now();
    let message = Message {
        payload: b"somebody calls",
        topic: &topic,
        expires_at: now,
        deadline: now,
    };

    let outcome = client
        .send(&endpoint, &Browser::new().keys(), &message)
        .await;

    assert_eq!(outcome, Outcome::TooLate);
}
