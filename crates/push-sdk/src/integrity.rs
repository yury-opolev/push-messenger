//! End-to-end checks of downloaded files (docs/attachments.md, "Digests"): the bytes must
//! match the SHA-256 the message carries and the `Content-Digest` (RFC 9530) of the
//! response, or the caller never sees them.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::header;
use sha2::{Digest, Sha256};

use crate::SdkError;
use crate::attachments::{AttachmentApi, Failure, refusal_within};
use crate::download::Source;

/// The most a download may bring when the file's size is not known: the largest file a
/// gateway can be configured to take.
const MAX_DOWNLOAD_BYTES: u64 = 250 * 1024 * 1024;

/// `sha-256=:<base64>:`, the value of `Content-Digest` and `Repr-Digest`.
pub(crate) fn digest_header(sha256: &[u8]) -> String {
    format!("sha-256=:{}:", STANDARD.encode(sha256))
}

/// The SHA-256 of a `Content-Digest` or `Repr-Digest` value; none when it has no
/// well-formed SHA-256 member.
pub(crate) fn parse_digest(value: &str) -> Option<Vec<u8>> {
    let member = value
        .split(',')
        .find_map(|member| member.trim().strip_prefix("sha-256="))?;
    let encoded = member.strip_prefix(':')?.strip_suffix(':')?;
    STANDARD
        .decode(encoded)
        .ok()
        .filter(|digest| digest.len() == 32)
}

fn stalled() -> Failure {
    Failure::local("the download stalled".to_owned())
}

fn mismatch(what: &str) -> SdkError {
    SdkError::Integrity(format!("the file does not match {what}"))
}

/// A download in progress: its bytes are counted and hashed as they come.
pub(crate) struct Transfer {
    response: reqwest::Response,
    announced: Option<Vec<u8>>,
    hasher: Sha256,
    received: u64,
    max: u64,
    idle: Duration,
}

impl Transfer {
    /// The next piece of the body; at most `max` bytes in all.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        let next = tokio::time::timeout(self.idle, self.response.chunk());
        let next = next.await.map_err(|_| stalled())?;
        let Some(chunk) = next.map_err(Failure::network)? else {
            return Ok(None);
        };
        self.received += chunk.len() as u64;
        if self.received > self.max {
            return Err(Failure::local(
                "the file is larger than announced".to_owned(),
            ));
        }
        self.hasher.update(&chunk);
        Ok(Some(chunk.to_vec()))
    }

    /// The end of the body: it must match `known` (the SHA-256 of the message's
    /// attachment) and the digest the response carried.
    pub fn finish(self, known: Option<&[u8]>) -> Result<(), SdkError> {
        let actual = self.hasher.finalize();
        if known.is_some_and(|known| known != actual.as_slice()) {
            return Err(mismatch("its SHA-256"));
        }
        if self
            .announced
            .as_deref()
            .is_some_and(|announced| announced != actual.as_slice())
        {
            return Err(mismatch("its Content-Digest"));
        }
        Ok(())
    }
}

impl AttachmentApi {
    /// Starts fetching the file of `source`: at most `max` bytes, or [`MAX_DOWNLOAD_BYTES`].
    pub async fn download(&self, source: &Source, max: Option<u64>) -> Result<Transfer, Failure> {
        let max = max.unwrap_or(MAX_DOWNLOAD_BYTES);
        let mut request = self.stream_request(reqwest::Method::GET, &source.url);
        if let Some(token) = &source.token {
            request = request.bearer_auth(token);
        }
        let response = tokio::time::timeout(self.idle(), request.send())
            .await
            .map_err(|_| stalled())?
            .map_err(Failure::network)?;
        if !response.status().is_success() {
            return Err(refusal_within(response, self.idle()).await);
        }
        if response.content_length().is_some_and(|length| length > max) {
            return Err(Failure::local(
                "the file is larger than announced".to_owned(),
            ));
        }
        let announced = [header::HeaderName::from_static("content-digest")]
            .into_iter()
            .chain([header::HeaderName::from_static("repr-digest")])
            .filter_map(|name| response.headers().get(name))
            .filter_map(|value| value.to_str().ok())
            .find_map(parse_digest);
        Ok(Transfer {
            response,
            announced,
            hasher: Sha256::new(),
            received: 0,
            max,
            idle: self.idle(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_header_round_trips_and_only_a_well_formed_sha256_is_taken() {
        let digest = Sha256::digest(b"hello").to_vec();
        let value = digest_header(&digest);
        assert!(value.starts_with("sha-256=:") && value.ends_with(':'));
        assert_eq!(parse_digest(&value), Some(digest.clone()));
        let among_others = format!("sha-512=:AAAA:, {value}");
        assert_eq!(parse_digest(&among_others), Some(digest));
        for bad in [
            "",
            "sha-256=AAAA",
            "sha-256=:not base64!:",
            "sha-256=:AAAA:",
            "md5=:AAAA:",
        ] {
            assert_eq!(parse_digest(bad), None, "{bad}");
        }
    }
}
