//! A copy in the archive, read as a stream: its header line first, and then the encrypted bytes,
//! which an [`EncryptedBlobStore`](push_blob::encryption::EncryptedBlobStore) reads by ranges
//! through the [`BlobStore`] of this type. Only the header is read into memory.

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use object_store::GetRange;
use push_domain::DomainResult;
use push_domain::{AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DomainError};
use std::ops::Range;

use super::CopyError;
use super::header::{CopyHeader, decode};
use crate::sink::{ObjectRead, SinkError, TrailStore};

/// The most bytes that a header line may take.
const HEADER_LIMIT: u64 = 64 * 1024;

pub struct Archived {
    store: TrailStore,
    name: String,
    pub header: CopyHeader,
    /// Where the encrypted bytes start in the object.
    offset: u64,
    total: u64,
}

impl Archived {
    /// The copy `name`, with its header read. `None` when the archive has no such object.
    pub async fn open(store: &TrailStore, name: &str) -> Result<Option<Archived>, CopyError> {
        let range = GetRange::Bounded(0..HEADER_LIMIT);
        let Some(read) = store.open_range(name, Some(range)).await? else {
            return Ok(None);
        };
        let first: Vec<Bytes> = read.body.try_collect().await?;
        let first = first.concat();
        let (header, rest) = decode(&first)?;
        Ok(Some(Archived {
            store: store.clone(),
            name: name.to_string(),
            header,
            offset: (first.len() - rest.len()) as u64,
            total: read.total,
        }))
    }

    /// The encrypted bytes, or the `range` of them.
    pub async fn ciphertext(
        &self,
        range: Option<Range<u64>>,
    ) -> Result<Option<ObjectRead>, SinkError> {
        let shifted = match range {
            Some(range) => GetRange::Bounded(self.offset + range.start..self.offset + range.end),
            None => GetRange::Offset(self.offset),
        };
        self.store.open_range(&self.name, Some(shifted)).await
    }
}

fn unsupported() -> DomainError {
    DomainError::Store("a copy in the archive is read only".into())
}

fn failed(error: SinkError) -> DomainError {
    DomainError::Store(error.to_string())
}

#[async_trait]
impl BlobStore for Archived {
    async fn put(&self, _: AttachmentId, _: ByteStream, _: u64) -> DomainResult<u64> {
        Err(unsupported())
    }

    async fn get(
        &self,
        _: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        let total_size = self.total - self.offset;
        let size = range
            .as_ref()
            .map_or(total_size, |range| range.end.saturating_sub(range.start));
        let read = self.ciphertext(range).await.map_err(failed)?;
        Ok(read.map(|read| BlobRead {
            body: Box::pin(read.body.map_err(failed)),
            size,
            total_size,
        }))
    }

    async fn delete(&self, _: AttachmentId) -> DomainResult<()> {
        Err(unsupported())
    }

    async fn list(&self, _: DateTime<Utc>, _: Option<String>) -> DomainResult<BlobPage> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests;
