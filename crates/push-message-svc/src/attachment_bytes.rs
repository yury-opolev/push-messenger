//! Byte lifecycle. Metadata is the authorization authority; object contents never select a format.

use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt;
use push_blob::{
    encryption::EncryptedBlobStore,
    keys::{Envelope, KeyWrapper},
};
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, BlobRead, BlobStore, ByteStream, DomainError,
    DomainResult,
};
use sha2::{Digest, Sha256};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static AUTH_FAILURES: AtomicU64 = AtomicU64::new(0);
static BYTE_FAILURES: AtomicU64 = AtomicU64::new(0);
static DELETE_FAILURES: AtomicU64 = AtomicU64::new(0);
static DELETED: AtomicU64 = AtomicU64::new(0);
static ORPHANS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn render_metrics() -> String {
    [
        (
            "push_attachment_authentication_failures_total",
            &AUTH_FAILURES,
        ),
        ("push_attachment_byte_failures_total", &BYTE_FAILURES),
        ("push_attachment_delete_failures_total", &DELETE_FAILURES),
        ("push_attachment_blobs_deleted_total", &DELETED),
        ("push_attachment_orphans_deleted_total", &ORPHANS),
    ]
    .into_iter()
    .map(|(name, value)| {
        format!(
            "# TYPE {name} counter\n{name} {}\n",
            value.load(Ordering::Relaxed)
        )
    })
    .collect()
}

fn observe<T>(id: AttachmentId, result: DomainResult<T>) -> DomainResult<T> {
    if let Err(error) = &result {
        let authentication =
            matches!(error, DomainError::Store(message) if message.contains("authentication"));
        if authentication {
            AUTH_FAILURES.fetch_add(1, Ordering::Relaxed);
        } else {
            BYTE_FAILURES.fetch_add(1, Ordering::Relaxed);
        }
        tracing::warn!(attachment_id=%id.0,class=if authentication { "authentication" } else { "byte_or_key_service" },"attachment byte operation failed");
    }
    result
}

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct AttachmentBytes {
    pub(crate) backend: String,
    postgres: Arc<dyn BlobStore>,
    object: Option<Arc<dyn BlobStore>>,
    pub(crate) keys: Option<Arc<dyn KeyWrapper>>,
    segment: u32,
    legacy: bool,
    fallback: bool,
}

fn unavailable() -> DomainError {
    DomainError::Store("attachment byte store unavailable".into())
}

impl AttachmentBytes {
    pub fn new(
        postgres: Arc<dyn BlobStore>,
        object: Option<Arc<dyn BlobStore>>,
        keys: Option<Arc<dyn KeyWrapper>>,
        segment: u32,
        legacy: bool,
        fallback: bool,
    ) -> DomainResult<Self> {
        if segment == 0 || segment > push_blob::encryption::MAX_SEGMENT_BYTES {
            return Err(unavailable());
        }
        Ok(Self {
            backend: if object.is_some() {
                "object-store"
            } else {
                "postgres"
            }
            .into(),
            postgres,
            object,
            keys,
            segment,
            legacy,
            fallback,
        })
    }

    fn raw(&self, backend: &str) -> DomainResult<Arc<dyn BlobStore>> {
        match backend {
            "postgres" => Ok(self.postgres.clone()),
            "object-store" => self.object.clone().ok_or_else(unavailable),
            _ => Err(unavailable()),
        }
    }

    pub async fn put(&self, attachment: &Attachment, body: ByteStream) -> DomainResult<BlobRecord> {
        self.put_sized(attachment.id, attachment.size, body).await
    }

    /// Writes `size` bytes of `body` as the object of `id`; a body of another length fails.
    pub async fn put_sized(
        &self,
        id: AttachmentId,
        size: u64,
        body: ByteStream,
    ) -> DomainResult<BlobRecord> {
        observe(id, self.put_at(id, size, id, body).await)
    }

    async fn put_at(
        &self,
        id: AttachmentId,
        size: u64,
        object_id: AttachmentId,
        body: ByteStream,
    ) -> DomainResult<BlobRecord> {
        let raw = self.raw(&self.backend)?;
        let envelope = if let Some(keys) = &self.keys {
            let encrypted = EncryptedBlobStore::new(raw, keys.clone(), self.segment)?;
            let envelope = encrypted.put_at(id, object_id, body, size, size).await?;
            Some(serde_json::to_string(&envelope).map_err(|_| unavailable())?)
        } else {
            let written = raw.put(object_id, body, size).await?;
            if written != size {
                // The store published a body of another length: leave nothing readable.
                let _ = raw.delete(object_id).await;
                return Err(unavailable());
            }
            None
        };
        Ok(BlobRecord {
            backend: self.backend.clone(),
            object_id,
            envelope,
        })
    }

    /// Removes the object of a write whose row will not be added. A failure leaves it to the
    /// orphan sweep, which collects it once it is old enough.
    pub async fn discard(&self, record: &BlobRecord) {
        let removed = match self.raw(&record.backend) {
            Ok(raw) => raw.delete(record.object_id).await.is_ok(),
            Err(_) => false,
        };
        if !removed {
            DELETE_FAILURES.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(attachment_id = %record.object_id.0, "a refused upload's bytes stay for the orphan sweep");
        }
    }

    pub async fn read(
        &self,
        id: AttachmentId,
        record: &BlobRecord,
    ) -> DomainResult<Option<BlobRead>> {
        self.read_range(id, record, None).await
    }

    /// The bytes of `range` (half-open, of the plaintext), or all of them.
    pub async fn read_range(
        &self,
        id: AttachmentId,
        record: &BlobRecord,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        if record.backend == "postgres" && self.backend != "postgres" && !self.fallback {
            return Err(unavailable());
        }
        let result = observe(id, self.read_record(id, record, self.legacy, range).await)?;
        Ok(result.map(|mut read| {
            read.body = Box::pin(read.body.map(move |part| observe(id, part)));
            read
        }))
    }

    async fn read_record(
        &self,
        id: AttachmentId,
        record: &BlobRecord,
        allow_legacy: bool,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        let raw = self.raw(&record.backend)?;
        if let Some(envelope) = &record.envelope {
            let envelope: Envelope = serde_json::from_str(envelope).map_err(|_| unavailable())?;
            let keys = self.keys.clone().ok_or_else(unavailable)?;
            EncryptedBlobStore::new(raw, keys, self.segment)?
                .get_at(id, record.object_id, &envelope, range)
                .await
        } else if self.keys.is_none() || allow_legacy {
            raw.get(record.object_id, range).await
        } else {
            Err(unavailable())
        }
    }

    /// Multi-replica leases expire after a crash. A stale worker cannot acknowledge a new lease.
    pub async fn drain(
        &self,
        metadata: &impl AttachmentStore,
        now: DateTime<Utc>,
    ) -> DomainResult<u64> {
        let mut removed = 0;
        for deletion in metadata.claim_blob_deletions(now, 64).await? {
            let success = match self.raw(&deletion.backend) {
                Ok(raw) => raw.delete(deletion.object_id).await.is_ok(),
                Err(_) => false,
            };
            if success {
                removed += 1;
                DELETED.fetch_add(1, Ordering::Relaxed);
            } else {
                DELETE_FAILURES.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(attachment_id = %deletion.object_id.0, class = "store_unavailable", "attachment deletion deferred");
            }
            metadata
                .finish_blob_deletion(deletion, success, now)
                .await?;
        }
        Ok(removed)
    }

    /// Bound work per run and restart the stable listing tomorrow; young uploads are never candidates.
    pub async fn repair(
        &self,
        metadata: &impl AttachmentStore,
        now: DateTime<Utc>,
    ) -> DomainResult<u64> {
        let mut removed = 0;
        for (backend, raw) in std::iter::once(("postgres", self.postgres.clone()))
            .chain(self.object.clone().map(|o| ("object-store", o)))
        {
            let (cutoff, mut cursor) = metadata.repair_cursor(backend, now).await?;
            raw.cleanup_staging(now - TimeDelta::hours(24), 256).await?;
            for _ in 0..16 {
                let page = raw.list(cutoff, cursor).await?;
                for id in page.ids {
                    if metadata.claim_orphan(id).await? {
                        raw.delete(id).await?;
                        metadata.finish_orphan(id).await?;
                        removed += 1;
                    }
                }
                cursor = page.next;
                metadata
                    .save_repair_cursor(backend, cutoff, cursor.clone())
                    .await?;
                if cursor.is_none() {
                    break;
                }
            }
        }
        tracing::info!(removed, "attachment orphan sweep completed");
        ORPHANS.fetch_add(removed, Ordering::Relaxed);
        Ok(removed)
    }

    /// A physical generation is never overwritten. Only a verified copy may replace a live reference.
    pub async fn migrate_one(
        &self,
        metadata: &impl AttachmentStore,
        attachment: &Attachment,
    ) -> DomainResult<bool> {
        let Some(old) = metadata.blob_record(attachment.id).await? else {
            return Ok(false);
        };
        if old.backend == self.backend && (old.envelope.is_some() || self.keys.is_none()) {
            self.verify(attachment, &old).await?;
            return Ok(false);
        }
        let source = self
            .read_record(attachment.id, &old, true, None)
            .await?
            .ok_or_else(unavailable)?;
        let new_id = AttachmentId::new();
        metadata.reserve_blob(new_id).await?;
        let new = self
            .put_at(attachment.id, attachment.size, new_id, source.body)
            .await?;
        self.verify(attachment, &new).await?;
        metadata.replace_blob(attachment.id, old, new).await
    }

    async fn verify(&self, attachment: &Attachment, record: &BlobRecord) -> DomainResult<()> {
        let mut read = self
            .read_record(attachment.id, record, true, None)
            .await?
            .ok_or_else(unavailable)?;
        if read.size != attachment.size {
            return Err(unavailable());
        }
        let mut hash = Sha256::new();
        let mut size = 0u64;
        while let Some(part) = read.body.next().await {
            let part = part?;
            size = size
                .checked_add(part.len() as u64)
                .ok_or_else(unavailable)?;
            if size > attachment.size {
                return Err(unavailable());
            }
            hash.update(&part);
        }
        if size != attachment.size || hash.finalize().as_slice() != attachment.sha256 {
            return Err(unavailable());
        }
        Ok(())
    }

    pub async fn rewrap_one(
        &self,
        metadata: &impl AttachmentStore,
        id: AttachmentId,
    ) -> DomainResult<bool> {
        let Some(old) = metadata.blob_record(id).await? else {
            return Ok(false);
        };
        let Some(serialized) = &old.envelope else {
            return Ok(false);
        };
        let mut envelope: Envelope = serde_json::from_str(serialized).map_err(|_| unavailable())?;
        let keys = self.keys.as_ref().ok_or_else(unavailable)?;
        let dek = keys.unwrap(&envelope.key).await?;
        let wrapped = keys.wrap(&dek).await?;
        if wrapped.key_id == envelope.key.key_id {
            return Ok(false);
        }
        envelope.key = wrapped;
        let mut replacement = old.clone();
        replacement.envelope = Some(serde_json::to_string(&envelope).map_err(|_| unavailable())?);
        metadata.replace_blob(id, old, replacement).await
    }
}
