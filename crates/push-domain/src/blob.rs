//! Private, media-independent byte storage. Authorization belongs to the caller.

use std::{ops::Range, pin::Pin};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::Stream;

use crate::{AttachmentId, DomainResult};

pub type ByteStream = Pin<Box<dyn Stream<Item = DomainResult<Bytes>> + Send>>;

pub struct BlobRead {
    pub body: ByteStream,
    /// Length of the returned range, not necessarily the whole object.
    pub size: u64,
    pub total_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobPage {
    pub ids: Vec<AttachmentId>,
    pub next: Option<String>,
}

#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Create only; never replace an existing id. Consume at most `max_bytes`.
    /// Stream failure or cancellation before publication leaves no readable object.
    async fn put(&self, id: AttachmentId, body: ByteStream, max_bytes: u64) -> DomainResult<u64>;

    /// Half-open range; invalid or out-of-bounds ranges fail rather than truncate.
    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>>;

    /// Idempotent, including when the id does not exist.
    async fn delete(&self, id: AttachmentId) -> DomainResult<()>;

    /// Bounded scan pages of ids last modified strictly before `before`.
    /// Ordering is unspecified; empty nonterminal pages and duplicate ids are
    /// possible. A lost local iterator restarts its sweep. Keep the cutoff
    /// unchanged and continue until the opaque `next` cursor is absent.
    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage>;

    /// Delete a bounded batch of completed, abandoned staging objects older than
    /// the upload grace cutoff. Backends without staging have nothing to remove.
    async fn cleanup_staging(&self, _before: DateTime<Utc>, _max: u32) -> DomainResult<u64> {
        Ok(0)
    }
}
