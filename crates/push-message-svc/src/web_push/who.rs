//! `who`: tells a device which of its contacts calls, and tells nobody else.
//!
//! A notification holds no name, no handle and no user id. It may hold `who`, a hash of the
//! caller's id under a key that only the server and the one device know. The device computes the
//! same hash for each of its contacts and finds the name in its own list. The same caller has
//! another `who` on every device.
//!
//! # The construction
//!
//! This is the only description. A client copies it with the test values below.
//!
//! ```text
//! who = base64url( first 16 bytes of HMAC-SHA-256( key, message ) )      22 characters, no "="
//!
//! key      the 32 bytes of who_key, which PUT /v1/devices/current/push answers in base64url
//! message  the 21 bytes of the ASCII text  push-messenger:who:v1
//!          one zero byte
//!          the 16 bytes of the caller's user id: the UUID in the order it is written,
//!          so 0190e2a0-... starts with 01 90 e2 a0
//! ```
//!
//! Another construction gets another text in place of `v1`.
//!
//! # Test values
//!
//! ```text
//! who_key  AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8      the bytes 00 01 02 ... 1f
//! user id  0190e2a0-0000-7000-8000-000000000001
//! who      O3hcvsVn7p-UwlC8gMs4nQ
//!          3b785cbec567ee9f94c250bc80cb389d                 the same 16 bytes in hex
//! ```
//!
//! # The key
//!
//! The server makes the key with a random generator when a browser subscribes. It is not the
//! `auth` secret of the subscription: that one belongs to the encryption. The key stays while
//! the subscription stays the same, and a new subscription gets a new one. Every PUT answers it,
//! so a page that lost it only has to renew. GET does not answer it.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::{UserId, WhoKey};
use ring::error::Unspecified;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};

/// Separates this hash from any other use of a key.
const DOMAIN: &[u8] = b"push-messenger:who:v1\0";
/// How much of the hash is used.
const WHO_BYTES: usize = 16;

/// A new random key for one subscription.
pub fn new_who_key() -> Result<WhoKey, Unspecified> {
    let mut key = [0; 32];
    SystemRandom::new().fill(&mut key)?;
    Ok(WhoKey(key))
}

/// The `who` of `caller` for the device that has `key`.
pub fn who(key: &WhoKey, caller: UserId) -> String {
    let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, &key.0));
    context.update(DOMAIN);
    context.update(caller.0.as_bytes());
    let hash = context.sign();
    URL_SAFE_NO_PAD.encode(&hash.as_ref()[..WHO_BYTES])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller() -> UserId {
        UserId("0190e2a0-0000-7000-8000-000000000001".parse().unwrap())
    }

    /// The values in the description above. A client has the same test, so do not change them.
    #[test]
    fn the_fixed_test_values() {
        let key = WhoKey(std::array::from_fn(|index| index as u8));

        assert_eq!(
            URL_SAFE_NO_PAD.encode(key.0),
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
        );
        assert_eq!(who(&key, caller()), "O3hcvsVn7p-UwlC8gMs4nQ");
        assert_eq!(who(&WhoKey([255; 32]), caller()), "0KwT7JDPPnah8iHu_QHIEQ");
    }

    #[test]
    fn it_differs_between_devices_and_between_callers() {
        let (one, other) = (new_who_key().unwrap(), new_who_key().unwrap());

        assert_ne!(one, other);
        assert_ne!(who(&one, caller()), who(&other, caller()));
        assert_ne!(who(&one, caller()), who(&one, UserId::new()));
        assert_eq!(who(&one, caller()), who(&one, caller()));
    }

    #[test]
    fn it_shows_no_part_of_the_callers_id() {
        let caller = caller();

        let shown = who(&new_who_key().unwrap(), caller);

        let bytes = URL_SAFE_NO_PAD.decode(shown).unwrap();
        assert_eq!(bytes.len(), 16);
        assert_ne!(bytes, caller.0.as_bytes());
    }
}
