//! The webhook sink: `POST` of the lines as NDJSON, signed with HMAC-SHA256.
//!
//! The receiver recomputes `HMAC-SHA256(secret, "<timestamp>.<body>")` over the timestamp
//! header and the body, and compares it with `X-Push-Audit-Signature: v1=<hex>`.

use std::fmt;
use std::fmt::Write;
use std::sync::Arc;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderValue};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::endpoint::Endpoint;
use super::post::Poster;
use super::queue::{Delivery, Transport};

pub const SIGNATURE_HEADER: &str = "x-push-audit-signature";
pub const TIMESTAMP_HEADER: &str = "x-push-audit-timestamp";

/// The sink that posts signed batches.
pub struct Webhook {
    poster: Poster,
    secret: Zeroizing<String>,
}

impl Webhook {
    pub fn new(client: reqwest::Client, endpoint: &Endpoint, secret: Zeroizing<String>) -> Webhook {
        Webhook {
            poster: Poster::new(client, endpoint),
            secret,
        }
    }
}

impl fmt::Debug for Webhook {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Webhook")
            .field("secret", &"[set]")
            .finish_non_exhaustive()
    }
}

/// The signature of `body` sent at `timestamp` (Unix seconds): `v1=` and lowercase hex.
pub fn sign(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let mut message = format!("{timestamp}.").into_bytes();
    message.extend_from_slice(body);
    format!("v1={}", hmac_hex(secret, &message))
}

fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize()
        .into_bytes()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[async_trait]
impl Transport for Webhook {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery {
        let body = lines.join("\n").into_bytes();
        let timestamp = chrono::Utc::now().timestamp();
        let signature = sign(self.secret.as_bytes(), timestamp, &body);
        let mut headers = HeaderMap::new();
        headers.insert(TIMESTAMP_HEADER, HeaderValue::from(timestamp));
        if let Ok(value) = HeaderValue::from_str(&signature) {
            headers.insert(SIGNATURE_HEADER, value);
        }
        self.poster
            .post(headers, "application/x-ndjson", body)
            .await
    }
}

#[cfg(test)]
mod tests;
