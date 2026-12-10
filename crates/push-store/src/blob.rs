//! PostgreSQL byte streams use fixed chunks; legacy bytea is read with bounded substring queries.

use crate::PgStore;
use crate::error::store_error;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use push_domain::{
    AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DomainError, DomainResult,
};
use std::ops::Range;
use uuid::Uuid;

#[derive(Clone)]
pub struct PgBlobStore(PgStore);

impl PgBlobStore {
    pub fn new(store: PgStore) -> Self {
        Self(store)
    }
    fn pool(&self) -> &sqlx::PgPool {
        self.0.pool()
    }
}

const CHUNK: usize = 64 * 1024;
const PAGE: i64 = 256;

#[async_trait]
impl BlobStore for PgStore {
    async fn put(&self, id: AttachmentId, body: ByteStream, max_bytes: u64) -> DomainResult<u64> {
        PgBlobStore::new(self.clone())
            .put(id, body, max_bytes)
            .await
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        PgBlobStore::new(self.clone()).get(id, range).await
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        PgBlobStore::new(self.clone()).delete(id).await
    }

    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage> {
        PgBlobStore::new(self.clone()).list(before, page).await
    }
}

fn invalid() -> DomainError {
    DomainError::Store("attachment blob operation failed".into())
}

#[async_trait]
impl BlobStore for PgBlobStore {
    async fn put(
        &self,
        id: AttachmentId,
        mut body: ByteStream,
        max_bytes: u64,
    ) -> DomainResult<u64> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        // The manifest's unique key serializes concurrent creators, without replacing anything.
        sqlx::query("INSERT INTO messaging.attachment_blob_objects(id,size) VALUES($1,0)")
            .bind(id.0)
            .execute(&mut *tx)
            .await
            .map_err(|_| invalid())?;
        let legacy: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messaging.attachment_data WHERE id=$1)",
        )
        .bind(id.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(store_error)?;
        if legacy {
            return Err(invalid());
        }
        let mut size = 0u64;
        let mut ordinal = 0i64;
        let mut pending = Vec::with_capacity(CHUNK);
        while let Some(part) = body.next().await {
            let mut part = part?;
            size = size.checked_add(part.len() as u64).ok_or_else(invalid)?;
            if size > max_bytes || size > i64::MAX as u64 {
                return Err(invalid());
            }
            while !part.is_empty() {
                let take = (CHUNK - pending.len()).min(part.len());
                pending.extend_from_slice(&part.split_to(take));
                if pending.len() == CHUNK {
                    sqlx::query("INSERT INTO messaging.attachment_blob_chunks(id,ordinal,data) VALUES($1,$2,$3)")
                        .bind(id.0).bind(ordinal).bind(&pending).execute(&mut *tx).await.map_err(store_error)?;
                    ordinal = ordinal.checked_add(1).ok_or_else(invalid)?;
                    pending.clear();
                }
            }
        }
        if !pending.is_empty() {
            sqlx::query(
                "INSERT INTO messaging.attachment_blob_chunks(id,ordinal,data) VALUES($1,$2,$3)",
            )
            .bind(id.0)
            .bind(ordinal)
            .bind(pending)
            .execute(&mut *tx)
            .await
            .map_err(store_error)?;
        }
        sqlx::query("UPDATE messaging.attachment_blob_objects SET size=$2,created_at=clock_timestamp() WHERE id=$1")
            .bind(id.0).bind(size as i64).execute(&mut *tx).await.map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(size)
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(store_error)?;
        let stored: Option<i64> =
            sqlx::query_scalar("SELECT size FROM messaging.attachment_blob_objects WHERE id=$1")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await
                .map_err(store_error)?;
        let chunked = stored.is_some();
        let total = if let Some(size) = stored {
            Some(size)
        } else {
            sqlx::query_scalar::<_, i64>(
                "SELECT octet_length(data)::bigint FROM messaging.attachment_data WHERE id=$1",
            )
            .bind(id.0)
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_error)?
        };
        let Some(total) = total else {
            return Ok(None);
        };
        let total = u64::try_from(total).map_err(|_| invalid())?;
        let selected = range.unwrap_or(0..total);
        if selected.start > selected.end || selected.end > total {
            return Err(invalid());
        }
        let size = selected.end - selected.start;
        let state = (tx, selected.start, selected.end);
        let body = stream::try_unfold(state, move |(mut tx, position, end)| async move {
            if position == end {
                return Ok(None);
            }
            let count = (end - position).min(CHUNK as u64 - position % CHUNK as u64);
            let bytes: Vec<u8> = if chunked {
                sqlx::query_scalar("SELECT substring(data FROM $3::integer FOR $4::integer) FROM messaging.attachment_blob_chunks WHERE id=$1 AND ordinal=$2")
                    .bind(id.0).bind((position / CHUNK as u64) as i64)
                    .bind((position % CHUNK as u64 + 1) as i32).bind(count as i32)
                    .fetch_optional(&mut *tx).await.map_err(store_error)?.ok_or_else(invalid)?
            } else {
                sqlx::query_scalar("SELECT substring(data FROM $2::integer FOR $3::integer) FROM messaging.attachment_data WHERE id=$1")
                    .bind(id.0).bind(i32::try_from(position + 1).map_err(|_| invalid())?).bind(count as i32)
                    .fetch_optional(&mut *tx).await.map_err(store_error)?.ok_or_else(invalid)?
            };
            if bytes.len() as u64 != count {
                return Err(invalid());
            }
            Ok(Some((bytes.into(), (tx, position + count, end))))
        });
        Ok(Some(BlobRead {
            body: Box::pin(body),
            size,
            total_size: total,
        }))
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        sqlx::query("DELETE FROM messaging.attachment_blob_objects WHERE id=$1")
            .bind(id.0)
            .execute(&mut *tx)
            .await
            .map_err(store_error)?;
        sqlx::query("DELETE FROM messaging.attachment_data WHERE id=$1")
            .bind(id.0)
            .execute(&mut *tx)
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(())
    }

    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage> {
        let after = page
            .map(|s| Uuid::parse_str(&s).map_err(|_| invalid()))
            .transpose()?
            .unwrap_or(Uuid::nil());
        // Materialize the UUID page before age checks: young rows consume the scan budget too.
        let rows: Vec<(Uuid, bool)> = sqlx::query_as(
            "WITH page AS MATERIALIZED (
                SELECT id FROM (
                    SELECT id FROM messaging.attachment_blob_objects WHERE id > $1
                    UNION ALL
                    SELECT id FROM messaging.attachment_data WHERE id > $1
                ) objects ORDER BY id LIMIT $2
             )
             SELECT page.id, COALESCE(COALESCE(objects.created_at, attachments.created_at) < $3, false)
             FROM page
             LEFT JOIN messaging.attachment_blob_objects objects ON objects.id = page.id
             LEFT JOIN messaging.attachments attachments ON attachments.id = page.id
             ORDER BY page.id",
        )
        .bind(after)
        .bind(PAGE)
        .bind(before)
        .fetch_all(self.pool())
        .await
        .map_err(store_error)?;
        let next = rows
            .last()
            .filter(|_| rows.len() == PAGE as usize)
            .map(|(id, _)| id.to_string());
        Ok(BlobPage {
            ids: rows
                .into_iter()
                .filter(|(_, eligible)| *eligible)
                .map(|(id, _)| AttachmentId(id))
                .collect(),
            next,
        })
    }
}
