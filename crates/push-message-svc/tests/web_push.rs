//! Web Push through the public parts of the library, with this test as the browser.

use push_message_svc::web_push::encrypt::{MAX_MESSAGE_BYTES, SubscriberKeys, seal};
use push_message_svc::web_push::endpoint::{Endpoint, PushService, Services};
use push_message_svc::web_push::send::{Message, Outcome, PushClient, Topic, Urgency};
use push_message_svc::web_push::vapid::Vapid;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use tokio::time::Instant;

use self::browser::{AUTH_SECRET, Browser};

#[path = "../src/web_push/testing/browser.rs"]
mod browser;

fn keys_of(browser: &Browser) -> SubscriberKeys {
    SubscriberKeys::new(&browser.public_key, &AUTH_SECRET).unwrap()
}

#[test]
fn the_browser_reads_what_the_server_sealed() {
    let browser = Browser::new();

    let body = seal(b"somebody calls", &keys_of(&browser)).unwrap();

    assert_eq!(browser.open(&body), b"somebody calls");
}

#[test]
fn every_message_has_the_same_size() {
    let keys = keys_of(&Browser::new());
    // Header, message with padding, delimiter and tag.
    let expected = 86 + MAX_MESSAGE_BYTES + 1 + 16;

    for length in [0, 1, 150, MAX_MESSAGE_BYTES] {
        let body = seal(&vec![b'a'; length], &keys).unwrap();
        assert_eq!(body.len(), expected, "a message of {length} bytes");
    }
}

#[test]
fn each_message_has_its_own_salt_and_key() {
    let keys = keys_of(&Browser::new());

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
    let client = PushClient::new(vapid(), None).unwrap();
    let services = Services::new([PushService::Google]);
    let endpoint = Endpoint::parse("https://fcm.googleapis.com/fcm/send/x", &services).unwrap();
    let topic = Topic::new("q83vEjRWeJCrze8SNFZ4kA").unwrap();
    let now = Instant::now();
    let message = Message {
        payload: b"somebody calls",
        topic: &topic,
        urgency: Urgency::High,
        expires_at: now,
        deadline: now,
    };

    let outcome = client
        .send(&endpoint, &keys_of(&Browser::new()), &message)
        .await;

    assert_eq!(outcome, Outcome::TooLate);
}
