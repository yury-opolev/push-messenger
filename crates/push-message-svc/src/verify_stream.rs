//! Checks the bytes of a download against the SHA-256 stored with them, as they stream.
//!
//! The last part is held back until the whole body has been hashed. A mismatch then ends the
//! stream with an error instead of that part, so a receiver that counts bytes sees a short
//! transfer and no one takes tampered bytes for a whole file.

use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::{StreamExt, stream};
use prost::bytes::Bytes;
use push_domain::{ByteStream, DomainError, DomainResult};
use sha2::{Digest, Sha256};

const SHA256_BYTES: usize = 32;

static INTEGRITY_FAILURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn render_metrics() -> String {
    let name = "push_attachment_integrity_failures_total";
    let value = INTEGRITY_FAILURES.load(Ordering::Relaxed);
    format!("# TYPE {name} counter\n{name} {value}\n")
}

/// `body`, checked against `expected`. An `expected` that is not a SHA-256 digest, as an
/// image stored without one has, leaves the body unchecked.
pub(crate) fn verified(body: ByteStream, expected: &[u8]) -> ByteStream {
    if expected.len() != SHA256_BYTES {
        return body;
    }
    let state = Verifying {
        body,
        hasher: Sha256::new(),
        expected: expected.to_vec(),
        held: None,
    };
    Box::pin(stream::unfold(Some(state), |state| async move {
        state?.step().await
    }))
}

struct Verifying {
    body: ByteStream,
    hasher: Sha256,
    expected: Vec<u8>,
    held: Option<Bytes>,
}

type Step = Option<(DomainResult<Bytes>, Option<Verifying>)>;

impl Verifying {
    async fn step(mut self) -> Step {
        loop {
            match self.body.next().await {
                Some(Ok(part)) => {
                    self.hasher.update(&part);
                    if let Some(earlier) = self.held.replace(part) {
                        return Some((Ok(earlier), Some(self)));
                    }
                }
                Some(Err(error)) => return Some((Err(error), None)),
                None => return self.finish(),
            }
        }
    }

    fn finish(self) -> Step {
        if self.hasher.finalize().as_slice() == self.expected {
            return self.held.map(|last| (Ok(last), None));
        }
        INTEGRITY_FAILURES.fetch_add(1, Ordering::Relaxed);
        tracing::error!("stored attachment bytes failed their digest");
        let failure = DomainError::Store("the stored bytes failed their digest".into());
        Some((Err(failure), None))
    }
}

#[cfg(test)]
mod tests;
