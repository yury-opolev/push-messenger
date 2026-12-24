//! Message encryption for Web Push (RFC 8291), in the `aes128gcm` content coding (RFC 8188).
//!
//! [`seal`] makes a new key pair and a new salt for each message. Everything after that is a
//! plain calculation without chance, so the tests can check it against the example of the RFC.

use std::fmt;

use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::error::Unspecified;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};

/// A P-256 public key in the uncompressed form: 0x04, then both coordinates.
const PUBLIC_KEY_BYTES: usize = 65;
/// The first byte of an uncompressed public key.
const UNCOMPRESSED: u8 = 0x04;
/// The length of the secret that the browser gives with its public key.
const AUTH_SECRET_BYTES: usize = 16;
const SALT_BYTES: usize = 16;
const CONTENT_KEY_BYTES: usize = 16;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const SHA256_BYTES: usize = 32;

/// The longest body that every push service takes (RFC 8291, section 4).
const MAX_BODY_BYTES: usize = 4096;
/// The record size in the header. A message is one record and must be shorter than this.
const RECORD_SIZE: u32 = 4096;
/// Salt, record size, length of the key and the key (RFC 8188, section 2.1).
const HEADER_BYTES: usize = SALT_BYTES + size_of::<u32>() + 1 + PUBLIC_KEY_BYTES;
/// Ends the message in the last record. Zeros may follow it.
const LAST_RECORD_DELIMITER: u8 = 0x02;

/// The longest message that fits into such a body.
const RFC_MAX_MESSAGE_BYTES: usize = MAX_BODY_BYTES - HEADER_BYTES - 1 - TAG_BYTES;

/// The longest message that [`seal`] takes. It fills up every message to this length, so the
/// size of a request tells nothing about what is in it.
pub const MAX_MESSAGE_BYTES: usize = 512;
const _: () = assert!(MAX_MESSAGE_BYTES <= RFC_MAX_MESSAGE_BYTES);

/// Why a subscription's keys were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidKeys {
    #[error("the public key is not an uncompressed P-256 key")]
    PublicKey,
    #[error("the authentication secret is not 16 bytes long")]
    AuthSecret,
}

/// Why a message was not sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SealError {
    #[error("the message is too long")]
    TooLong,
    /// Most often the browser's public key is not a point on the curve.
    #[error("the keys cannot be used")]
    Keys,
}

impl From<Unspecified> for SealError {
    fn from(_: Unspecified) -> Self {
        Self::Keys
    }
}

/// The keys a browser gives with its subscription, `p256dh` and `auth`.
#[derive(Clone, PartialEq, Eq)]
pub struct SubscriberKeys {
    public_key: [u8; PUBLIC_KEY_BYTES],
    auth_secret: [u8; AUTH_SECRET_BYTES],
}

impl SubscriberKeys {
    /// Takes the decoded values. Whether the public key is a point on the curve shows only when
    /// a message is sealed.
    pub fn new(public_key: &[u8], auth_secret: &[u8]) -> Result<Self, InvalidKeys> {
        let public_key: [u8; PUBLIC_KEY_BYTES] =
            public_key.try_into().map_err(|_| InvalidKeys::PublicKey)?;
        if public_key[0] != UNCOMPRESSED {
            return Err(InvalidKeys::PublicKey);
        }
        Ok(Self {
            public_key,
            auth_secret: auth_secret
                .try_into()
                .map_err(|_| InvalidKeys::AuthSecret)?,
        })
    }
}

impl fmt::Debug for SubscriberKeys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SubscriberKeys(redacted)")
    }
}

/// What encrypts one message. No `Debug`: it is secret.
struct Keys {
    content_key: [u8; CONTENT_KEY_BYTES],
    nonce: [u8; NONCE_BYTES],
}

/// Encrypts `message` for the browser that owns `subscriber`: the whole body of the request.
pub fn seal(message: &[u8], subscriber: &SubscriberKeys) -> Result<Vec<u8>, SealError> {
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(SealError::TooLong);
    }
    let random = SystemRandom::new();
    let mut salt = [0; SALT_BYTES];
    random.fill(&mut salt)?;
    let private_key = EphemeralPrivateKey::generate(&ECDH_P256, &random)?;
    let mut public_key = [0; PUBLIC_KEY_BYTES];
    public_key.copy_from_slice(private_key.compute_public_key()?.as_ref());

    let peer = UnparsedPublicKey::new(&ECDH_P256, &subscriber.public_key);
    let keys = agree_ephemeral(private_key, &peer, |shared_secret| {
        derive(shared_secret, subscriber, &public_key, &salt)
    })?;
    encode(message, MAX_MESSAGE_BYTES, &keys, &public_key, &salt)
}

/// The key and the nonce for one message, from the secret that both sides agreed on
/// (RFC 8291, section 3.4).
fn derive(
    shared_secret: &[u8],
    subscriber: &SubscriberKeys,
    server_public_key: &[u8; PUBLIC_KEY_BYTES],
    salt: &[u8; SALT_BYTES],
) -> Keys {
    let material = input_keying_material(shared_secret, subscriber, server_public_key);
    content_keys(&material, salt)
}

/// Mixes the browser's authentication secret and both public keys into the shared secret
/// (RFC 8291, section 3.3).
fn input_keying_material(
    shared_secret: &[u8],
    subscriber: &SubscriberKeys,
    server_public_key: &[u8; PUBLIC_KEY_BYTES],
) -> [u8; SHA256_BYTES] {
    let key = hmac_sha256(&subscriber.auth_secret, &[shared_secret]);
    let info = [
        b"WebPush: info\0".as_slice(),
        &subscriber.public_key,
        server_public_key,
        &[1],
    ];
    hmac_sha256(&key, &info)
}

/// The key and the nonce of the first record (RFC 8188, sections 2.2 and 2.3).
fn content_keys(input_keying_material: &[u8], salt: &[u8; SALT_BYTES]) -> Keys {
    let key = hmac_sha256(salt, &[input_keying_material]);
    Keys {
        content_key: first_bytes(hmac_sha256(&key, &[b"Content-Encoding: aes128gcm\0\x01"])),
        nonce: first_bytes(hmac_sha256(&key, &[b"Content-Encoding: nonce\0\x01"])),
    }
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; SHA256_BYTES] {
    let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, key));
    for part in parts {
        context.update(part);
    }
    let mut output = [0; SHA256_BYTES];
    output.copy_from_slice(context.sign().as_ref());
    output
}

fn first_bytes<const LENGTH: usize>(bytes: [u8; SHA256_BYTES]) -> [u8; LENGTH] {
    std::array::from_fn(|index| bytes[index])
}

/// The body: a header, then `message` filled up to `padded_length` in one encrypted record.
fn encode(
    message: &[u8],
    padded_length: usize,
    keys: &Keys,
    server_public_key: &[u8; PUBLIC_KEY_BYTES],
    salt: &[u8; SALT_BYTES],
) -> Result<Vec<u8>, SealError> {
    let mut record = message.to_vec();
    record.push(LAST_RECORD_DELIMITER);
    record.resize(padded_length + 1, 0);
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &keys.content_key)?);
    let nonce = Nonce::assume_unique_for_key(keys.nonce);
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut record)?;

    let mut body = Vec::with_capacity(HEADER_BYTES + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(PUBLIC_KEY_BYTES as u8);
    body.extend_from_slice(server_public_key);
    body.append(&mut record);
    Ok(body)
}

#[cfg(test)]
mod tests;
