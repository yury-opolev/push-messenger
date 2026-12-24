//! Who sends: the `Authorization` header of a Web Push request (VAPID, RFC 8292).
//!
//! The header holds a token, signed with this server's P-256 key, and the public key. The
//! browser subscribed with that public key, so nobody else can push to the subscription.

use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use ring::error::Unspecified;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::json;

/// How long a token is good. The RFC allows at most 24 hours; half of that leaves room for a
/// clock that is wrong.
const TOKEN_LIFETIME: TimeDelta = TimeDelta::hours(12);
/// The longest contact address.
const MAX_SUBJECT_BYTES: usize = 256;

/// Why the identity of the server was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidVapid {
    #[error(
        "expected a P-256 private key in PKCS#8 as PEM, which starts with -----BEGIN PRIVATE \
         KEY-----. Make one with: openssl genpkey -algorithm EC -pkeyopt \
         ec_paramgen_curve:P-256"
    )]
    Key,
    #[error("expected an https: or a mailto: address without spaces, of at most 256 characters")]
    Subject,
}

/// This server's identity for push services: its signing key and a contact address.
#[derive(Clone)]
pub struct Vapid {
    key: Arc<EcdsaKeyPair>,
    public_key: String,
    subject: String,
}

impl Vapid {
    /// As [`Vapid::new`], with the private key as `openssl genpkey` writes it.
    pub fn from_pem(private_key: &str, subject: &str) -> Result<Self, InvalidVapid> {
        let private_key = der_of(private_key).ok_or(InvalidVapid::Key)?;
        Self::new(&private_key, subject)
    }

    /// `private_key` is PKCS#8 (DER) and holds the public key too. `subject` is the address at
    /// which a push service can reach the people who run this server.
    pub fn new(private_key: &[u8], subject: &str) -> Result<Self, InvalidVapid> {
        if !is_contact(subject) {
            return Err(InvalidVapid::Subject);
        }
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            private_key,
            &SystemRandom::new(),
        )
        .map_err(|_| InvalidVapid::Key)?;
        Ok(Self {
            public_key: URL_SAFE_NO_PAD.encode(key.public_key()),
            key: Arc::new(key),
            subject: subject.to_owned(),
        })
    }

    /// The public key in base64url, which the browser needs to subscribe.
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// The value of `Authorization` for a request to `audience`, the origin of the endpoint.
    pub fn authorization(&self, audience: &str, now: DateTime<Utc>) -> Result<String, Unspecified> {
        let header = json!({"typ": "JWT", "alg": "ES256"});
        let claims = json!({
            "aud": audience,
            "exp": (now + TOKEN_LIFETIME).timestamp(),
            "sub": self.subject,
        });
        let signed = [header, claims]
            .map(|part| URL_SAFE_NO_PAD.encode(part.to_string()))
            .join(".");
        let signature = self.key.sign(&SystemRandom::new(), signed.as_bytes())?;
        let signature = URL_SAFE_NO_PAD.encode(signature);
        Ok(format!(
            "vapid t={signed}.{signature}, k={}",
            self.public_key
        ))
    }
}

/// The bytes of a private key in PEM.
fn der_of(pem: &str) -> Option<Vec<u8>> {
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PRIVATE KEY-----")?
        .strip_suffix("-----END PRIVATE KEY-----")?;
    let base64: String = body.split_ascii_whitespace().collect();
    STANDARD.decode(base64).ok()
}

/// Whether `subject` is a `mailto:` or an `https:` address (RFC 8292, section 2.1) without
/// spaces, which some push services refuse.
fn is_contact(subject: &str) -> bool {
    let address = subject
        .strip_prefix("mailto:")
        .or_else(|| subject.strip_prefix("https://"));
    address.is_some_and(|address| !address.is_empty())
        && subject.len() <= MAX_SUBJECT_BYTES
        && subject.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Two private keys are the same when their public keys are.
impl PartialEq for Vapid {
    fn eq(&self, other: &Self) -> bool {
        self.public_key == other.public_key && self.subject == other.subject
    }
}

impl Eq for Vapid {}

impl fmt::Debug for Vapid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Vapid(redacted)")
    }
}

#[cfg(test)]
mod tests;
