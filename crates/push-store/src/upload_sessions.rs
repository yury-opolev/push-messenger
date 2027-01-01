//! Resumable upload sessions in PostgreSQL (migration 0033): the sessions, their chunks and
//! the queue of the staged objects they leave behind.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::attachments::BlobRecord;
use push_domain::{
    AttachmentId, AttachmentKind, ChunkRetries, DomainError, DomainResult, SessionLimits,
    StorageLimit, Store, Tx, UploadChunk, UploadSession, UploadSessionId, UploadSessionStore,
    UserId,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

use crate::attachment_files::storage_used;
use crate::attachments::{consume_intent, convert, quota_usage};
use crate::error::store_error;
use crate::store::PgStore;
use crate::upload_log::{self, Entry};

/// How long a user whose open sessions are all taken waits to try again.
const SESSIONS_FULL_RETRY_S: u32 = 60;

fn session_of(row: &PgRow) -> DomainResult<UploadSession> {
    let size = |name: &str| -> DomainResult<u64> {
        let value: i64 = row.try_get(name).map_err(store_error)?;
        Ok(value.unsigned_abs())
    };
    Ok(UploadSession {
        id: UploadSessionId(row.try_get("id").map_err(store_error)?),
        user: UserId(row.try_get("user_id").map_err(store_error)?),
        declared_size: size("declared_size")?,
        sha256: row.try_get("sha256").map_err(store_error)?,
        chunk_size: size("chunk_size")?,
        file_name: row.try_get("file_name").map_err(store_error)?,
        declared_type: row.try_get("declared_type").map_err(store_error)?,
        expires_at: row.try_get("expires_at").map_err(store_error)?,
    })
}

fn chunk_of(row: &PgRow) -> DomainResult<UploadChunk> {
    let index: i32 = row.try_get("chunk_index").map_err(store_error)?;
    let size: i64 = row.try_get("size").map_err(store_error)?;
    let object: uuid::Uuid = row.try_get("object_id").map_err(store_error)?;
    Ok(UploadChunk {
        index: index.unsigned_abs(),
        size: size.unsigned_abs(),
        sha256: row.try_get("sha256").map_err(store_error)?,
        blob: BlobRecord {
            backend: row.try_get("backend").map_err(store_error)?,
            object_id: AttachmentId(object),
            envelope: row.try_get("envelope").map_err(store_error)?,
        },
    })
}

async fn open_sessions(conn: &mut PgConnection, user: UserId) -> DomainResult<i64> {
    sqlx::query_scalar("SELECT count(*) FROM messaging.attachment_upload_sessions WHERE user_id=$1")
        .bind(user.0)
        .fetch_one(conn)
        .await
        .map_err(store_error)
}

/// Deletes the session, which deletes its chunks, and queues their objects; whether it was there.
/// The session row is locked first, so a chunk being added commits before the chunks are read.
async fn close_in(conn: &mut PgConnection, id: UploadSessionId) -> DomainResult<bool> {
    let held: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM messaging.attachment_upload_sessions WHERE id=$1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    if held.is_none() {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO messaging.attachment_blob_deletions(id, backend) \
         SELECT object_id, backend FROM messaging.attachment_upload_chunks WHERE session_id=$1 \
         ON CONFLICT DO NOTHING",
    )
    .bind(id.0)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    let deleted = sqlx::query("DELETE FROM messaging.attachment_upload_sessions WHERE id=$1")
        .bind(id.0)
        .execute(conn)
        .await
        .map_err(store_error)?;
    Ok(deleted.rows_affected() == 1)
}

/// The user of the session, which stays locked until the transaction ends.
async fn owner_of(conn: &mut PgConnection, id: UploadSessionId) -> DomainResult<Option<UserId>> {
    let owner: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM messaging.attachment_upload_sessions WHERE id=$1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    Ok(owner.map(UserId))
}

/// Closes the session of `user` that the file being stored completes. Under the user's lock.
pub(crate) async fn close_completed(
    conn: &mut PgConnection,
    id: UploadSessionId,
    user: UserId,
) -> DomainResult<()> {
    if owner_of(&mut *conn, id).await? != Some(user) {
        return Err(DomainError::TargetNotFound);
    }
    close_in(conn, id).await?;
    Ok(())
}

/// Closes every session of `user`, as the deletion of their account does.
pub(crate) async fn close_sessions_of(conn: &mut PgConnection, user: UserId) -> DomainResult<()> {
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM messaging.attachment_upload_sessions WHERE user_id=$1 FOR UPDATE",
    )
    .bind(user.0)
    .fetch_all(&mut *conn)
    .await
    .map_err(store_error)?;
    for id in ids {
        close_in(&mut *conn, UploadSessionId(id)).await?;
    }
    Ok(())
}

async fn insert_session(conn: &mut PgConnection, session: &UploadSession) -> DomainResult<()> {
    sqlx::query(
        "INSERT INTO messaging.attachment_upload_sessions \
         (id, user_id, declared_size, sha256, chunk_size, file_name, declared_type, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(session.id.0)
    .bind(session.user.0)
    .bind(convert::<i64, u64>(session.declared_size, "declared size")?)
    .bind(&session.sha256)
    .bind(convert::<i64, u64>(session.chunk_size, "chunk size")?)
    .bind(&session.file_name)
    .bind(&session.declared_type)
    .bind(session.expires_at)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn insert_chunk(
    conn: &mut PgConnection,
    id: UploadSessionId,
    chunk: &UploadChunk,
) -> DomainResult<()> {
    sqlx::query(
        "INSERT INTO messaging.attachment_upload_chunks \
         (session_id, chunk_index, size, sha256, backend, object_id, envelope) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id.0)
    .bind(convert::<i32, u32>(chunk.index, "chunk index")?)
    .bind(convert::<i64, u64>(chunk.size, "chunk size")?)
    .bind(&chunk.sha256)
    .bind(&chunk.blob.backend)
    .bind(chunk.blob.object_id.0)
    .bind(&chunk.blob.envelope)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

#[async_trait]
impl UploadSessionStore for PgStore {
    async fn open_session(
        &self,
        session: UploadSession,
        limits: SessionLimits,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut tx = self.begin().await?;
        tx.lock_users(&[session.user]).await?;
        if tx.is_user_deleted(session.user).await? {
            return Err(DomainError::UnknownDevice);
        }
        let conn = tx.conn();
        if open_sessions(&mut *conn, session.user).await? >= i64::from(limits.max_open) {
            return Err(DomainError::RateLimited {
                retry_after_s: SESSIONS_FULL_RETRY_S,
            });
        }
        let used = storage_used(&mut *conn, session.user).await?;
        limits
            .storage
            .check_storage(used, session.declared_size)
            .map_err(|remaining| DomainError::StorageExceeded {
                limit: StorageLimit::Total,
                remaining,
            })?;
        let usage = quota_usage(&mut *conn, session.user, now).await?;
        limits.check_usage(&usage, session.declared_size, now)?;
        insert_session(&mut *conn, &session).await?;
        let entry = Entry::Upload(AttachmentKind::File);
        upload_log::note(&mut *conn, session.user, entry, 0, now).await?;
        tx.commit().await
    }

    async fn upload_session(
        &self,
        id: UploadSessionId,
    ) -> DomainResult<Option<(UploadSession, Vec<UploadChunk>)>> {
        let row = sqlx::query("SELECT * FROM messaging.attachment_upload_sessions WHERE id=$1")
            .bind(id.0)
            .fetch_optional(self.pool())
            .await
            .map_err(store_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let rows = sqlx::query(
            "SELECT * FROM messaging.attachment_upload_chunks WHERE session_id=$1 \
             ORDER BY chunk_index",
        )
        .bind(id.0)
        .fetch_all(self.pool())
        .await
        .map_err(store_error)?;
        let chunks = rows.iter().map(chunk_of).collect::<DomainResult<_>>()?;
        Ok(Some((session_of(&row)?, chunks)))
    }

    async fn add_chunk(
        &self,
        id: UploadSessionId,
        chunk: UploadChunk,
        retries: ChunkRetries,
        now: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let mut tx = self.begin().await?;
        let conn = tx.conn();
        let held: Option<(uuid::Uuid, i64)> = sqlx::query_as(
            "SELECT user_id, \
             (SELECT count(*) FROM messaging.attachment_upload_chunks WHERE session_id=$1) \
             FROM messaging.attachment_upload_sessions WHERE id=$1 FOR UPDATE",
        )
        .bind(id.0)
        .fetch_optional(&mut *conn)
        .await
        .map_err(store_error)?;
        let Some((user, _)) = held.filter(|(_, count)| *count == i64::from(chunk.index)) else {
            return Ok(false);
        };
        consume_intent(&mut *conn, chunk.blob.object_id).await?;
        insert_chunk(&mut *conn, id, &chunk).await?;
        upload_log::note_chunk(&mut *conn, (UserId(user), id), chunk.size, retries, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn note_try(
        &self,
        id: UploadSessionId,
        user: UserId,
        bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut tx = self.begin().await?;
        tx.lock_users(&[user]).await?;
        if !tx.is_user_deleted(user).await? {
            upload_log::note(tx.conn(), user, Entry::Try(id), bytes, now).await?;
        }
        tx.commit().await
    }

    async fn tried_bytes(&self, id: UploadSessionId, now: DateTime<Utc>) -> DomainResult<u64> {
        let mut tx = self.begin().await?;
        let tried = match owner_of(tx.conn(), id).await? {
            Some(user) => upload_log::tries(tx.conn(), user, id, now).await?,
            None => 0,
        };
        tx.commit().await?;
        Ok(tried)
    }

    async fn close_session(&self, id: UploadSessionId) -> DomainResult<bool> {
        let mut tx = self.begin().await?;
        let closed = close_in(tx.conn(), id).await?;
        tx.commit().await?;
        Ok(closed)
    }

    async fn expire_sessions(&self, now: DateTime<Utc>) -> DomainResult<u64> {
        let mut tx = self.begin().await?;
        let conn = tx.conn();
        let expired: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM messaging.attachment_upload_sessions WHERE expires_at <= $1 \
             FOR UPDATE SKIP LOCKED",
        )
        .bind(now)
        .fetch_all(&mut *conn)
        .await
        .map_err(store_error)?;
        for id in &expired {
            close_in(&mut *conn, UploadSessionId(*id)).await?;
        }
        tx.commit().await?;
        Ok(expired.len() as u64)
    }
}
