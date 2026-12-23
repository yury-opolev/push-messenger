//! A view of the attachment store that hashes the bytes of every ranged read it serves. The
//! decrypting reader asks for the header and then for the segments, one range after the other,
//! so the hash is that of the whole encrypted object, in order.

use std::ops::Range;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use push_domain::{AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DomainResult};
use sha2::{Digest, Sha256};

/// The hash of the bytes that were read.
pub type Tap = Arc<Mutex<Sha256>>;

pub struct Tapped {
    inner: Arc<dyn BlobStore>,
    tap: Tap,
}

impl Tapped {
    pub fn new(inner: Arc<dyn BlobStore>, tap: Tap) -> Tapped {
        Tapped { inner, tap }
    }
}

#[async_trait]
impl BlobStore for Tapped {
    async fn put(&self, id: AttachmentId, body: ByteStream, max: u64) -> DomainResult<u64> {
        self.inner.put(id, body, max).await
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        let Some(read) = self.inner.get(id, range).await? else {
            return Ok(None);
        };
        let tap = self.tap.clone();
        let body = read.body.inspect_ok(move |part| {
            tap.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .update(part);
        });
        Ok(Some(BlobRead {
            body: Box::pin(body),
            ..read
        }))
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        self.inner.delete(id).await
    }

    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage> {
        self.inner.list(before, page).await
    }
}

#[cfg(test)]
mod tests;
