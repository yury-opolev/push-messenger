//! Attachments on PostgreSQL (spec 2026-12-09 image attachments §3, "Storage").
//!
//! Metadata lives in `messaging.attachments`; byte I/O belongs to `PgBlobStore`.
//! The quotas count rows of `messaging.attachment_uploads`.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::attachments::{QUOTA_DAY, QUOTA_HOUR};
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, ConversationId, DomainError, DomainResult, GcReport,
    MessageId, Quota, QuotaUsage, Store, Tx, UPLOAD_TTL, UserId, ValidationError, check_quota,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::error::store_error;
use crate::locks;
use crate::store::PgStore;
use push_domain::attachments::{BlobDeletion, BlobRecord};

async fn lock_blob(conn: &mut PgConnection, id: AttachmentId) -> DomainResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('attachment-blob:' || $1::uuid::text,0))",
    )
    .bind(id.0)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn consume_intent(conn: &mut PgConnection, id: AttachmentId) -> DomainResult<()> {
    lock_blob(&mut *conn, id).await?;
    let consumed: Option<Uuid> = sqlx::query_scalar("DELETE FROM messaging.attachment_blob_intents WHERE id=$1 AND state='uploading' AND expires_at>clock_timestamp() RETURNING id")
        .bind(id.0).fetch_optional(conn).await.map_err(store_error)?;
    if consumed.is_none() {
        return Err(DomainError::Store(
            "attachment publication reservation expired".into(),
        ));
    }
    Ok(())
}

/// The metadata columns [`attachment`] reads; never the bytes.
const COLUMNS: &str = "id, uploader_id, conversation_id, message_id, ordinal, media_type, \
                       size, width, height, sha256, thumbnail, created_at, claimed_at";

fn decode_error(message: String) -> sqlx::Error {
    sqlx::Error::Decode(message.into())
}

fn attachment(row: &PgRow) -> Result<Attachment, sqlx::Error> {
    let size: i64 = row.try_get("size")?;
    let width: i32 = row.try_get("width")?;
    let height: i32 = row.try_get("height")?;
    let ordinal: Option<i16> = row.try_get("ordinal")?;
    let conversation: Option<Uuid> = row.try_get("conversation_id")?;
    let message: Option<Uuid> = row.try_get("message_id")?;
    Ok(Attachment {
        id: AttachmentId(row.try_get("id")?),
        uploader: UserId(row.try_get("uploader_id")?),
        conversation: conversation.map(ConversationId),
        message: message.map(MessageId),
        ordinal: ordinal.unwrap_or(0),
        media_type: row.try_get("media_type")?,
        size: u64::try_from(size).map_err(|_| decode_error(format!("size is {size}")))?,
        width: u32::try_from(width).map_err(|_| decode_error(format!("width is {width}")))?,
        height: u32::try_from(height).map_err(|_| decode_error(format!("height is {height}")))?,
        sha256: row.try_get("sha256")?,
        thumbnail: row.try_get("thumbnail")?,
        created_at: row.try_get("created_at")?,
        claimed_at: row.try_get("claimed_at")?,
    })
}

fn read_all(rows: &[PgRow]) -> DomainResult<Vec<Attachment>> {
    rows.iter()
        .map(|row| attachment(row).map_err(store_error))
        .collect()
}

/// A number converted to the type the schema or the domain keeps it in.
fn convert<T: TryFrom<U>, U: Copy + std::fmt::Display>(value: U, what: &str) -> DomainResult<T> {
    T::try_from(value).map_err(|_| DomainError::Store(format!("{what} {value} is out of range")))
}

/// See [`AttachmentStore::quota_usage`]: one read of the last day of `user`'s log.
async fn quota_usage(
    conn: &mut PgConnection,
    user: UserId,
    now: DateTime<Utc>,
) -> DomainResult<QuotaUsage> {
    let rows: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT at, bytes FROM messaging.attachment_uploads \
         WHERE user_id = $1 AND at > $2 ORDER BY at",
    )
    .bind(user.0)
    .bind(now - QUOTA_DAY)
    .fetch_all(conn)
    .await
    .map_err(store_error)?;
    let day_log = rows
        .into_iter()
        .map(|(at, bytes)| Ok((at, convert::<u64, i64>(bytes, "bytes")?)))
        .collect::<DomainResult<Vec<_>>>()?;
    let hour: Vec<DateTime<Utc>> = day_log
        .iter()
        .map(|(at, _)| *at)
        .filter(|at| *at > now - QUOTA_HOUR)
        .collect();
    Ok(QuotaUsage {
        uploads_last_hour: convert(hour.len(), "uploads")?,
        oldest_upload_in_hour: hour.first().copied(),
        bytes_last_day: day_log.iter().map(|(_, bytes)| bytes).sum(),
        day_log,
    })
}

/// Why `uploader` may not claim `attachment` at `now`, if they may not.
fn claim_problem(
    attachment: &Attachment,
    uploader: UserId,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if attachment.uploader != uploader {
        Some("not your upload")
    } else if attachment.message.is_some() {
        Some("already used")
    } else if attachment.created_at <= now - UPLOAD_TTL {
        Some("expired")
    } else {
        None
    }
}

/// See [`push_domain::Tx::claim_attachments`].
pub(crate) async fn claim(
    conn: &mut PgConnection,
    ids: &[AttachmentId],
    uploader: UserId,
    conversation: ConversationId,
    message: MessageId,
    now: DateTime<Utc>,
) -> DomainResult<Vec<Attachment>> {
    let keys: Vec<Uuid> = ids.iter().map(|id| id.0).collect();
    // Locked in id order, so two claims of overlapping uploads cannot deadlock.
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM messaging.attachments WHERE id = ANY($1) ORDER BY id FOR UPDATE"
    ))
    .bind(&keys)
    .fetch_all(&mut *conn)
    .await
    .map_err(store_error)?;
    let mut found: HashMap<AttachmentId, Attachment> = read_all(&rows)?
        .into_iter()
        .map(|attachment| (attachment.id, attachment))
        .collect();
    let mut seen = HashSet::new();
    let mut claimed = Vec::with_capacity(ids.len());
    for (ordinal, id) in ids.iter().enumerate() {
        let problem = if !seen.insert(*id) {
            Some("already used")
        } else {
            match found.remove(id) {
                None => Some("unknown attachment"),
                Some(mut attachment) => match claim_problem(&attachment, uploader, now) {
                    Some(problem) => Some(problem),
                    None => {
                        attachment.conversation = Some(conversation);
                        attachment.message = Some(message);
                        attachment.ordinal = convert(ordinal, "ordinal")?;
                        attachment.claimed_at = Some(now);
                        claimed.push(attachment);
                        None
                    }
                },
            }
        };
        if let Some(problem) = problem {
            return Err(ValidationError::Attachment(problem).into());
        }
    }
    for attachment in &claimed {
        sqlx::query(
            "UPDATE messaging.attachments \
             SET conversation_id = $2, message_id = $3, ordinal = $4, claimed_at = $5 \
             WHERE id = $1",
        )
        .bind(attachment.id.0)
        .bind(conversation.0)
        .bind(message.0)
        .bind(attachment.ordinal)
        .bind(now)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    }
    Ok(claimed)
}

/// See [`push_domain::Tx::attachments_of`].
pub(crate) async fn of_messages(
    conn: &mut PgConnection,
    messages: &[MessageId],
) -> DomainResult<Vec<Attachment>> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<Uuid> = messages.iter().map(|message| message.0).collect();
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM messaging.attachments \
         WHERE message_id = ANY($1) ORDER BY message_id, ordinal"
    ))
    .bind(&keys)
    .fetch_all(conn)
    .await
    .map_err(store_error)?;
    read_all(&rows)
}

/// See [`push_domain::Tx::delete_message_attachments`].
pub(crate) async fn delete_of_message(
    conn: &mut PgConnection,
    message: MessageId,
) -> DomainResult<()> {
    sqlx::query("DELETE FROM messaging.attachments WHERE message_id = $1")
        .bind(message.0)
        .execute(conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

/// See [`push_domain::Tx::delete_user_attachments`].
pub(crate) async fn delete_of_user(conn: &mut PgConnection, user: UserId) -> DomainResult<()> {
    sqlx::query("DELETE FROM messaging.attachments WHERE uploader_id = $1")
        .bind(user.0)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    sqlx::query("DELETE FROM messaging.attachment_uploads WHERE user_id = $1")
        .bind(user.0)
        .execute(conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

#[async_trait]
impl AttachmentStore for PgStore {
    async fn reserve_blob(&self, object_id: AttachmentId) -> DomainResult<()> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        lock_blob(&mut tx, object_id).await?;
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messaging.attachments WHERE id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_records WHERE object_id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_deletions WHERE id=$1)")
            .bind(object_id.0).fetch_one(&mut *tx).await.map_err(store_error)?;
        if live {
            return Err(DomainError::Conflict);
        }
        sqlx::query("INSERT INTO messaging.attachment_blob_intents(id,state,expires_at) VALUES($1,'uploading',clock_timestamp()+interval '1 hour')")
            .bind(object_id.0).execute(&mut *tx).await.map_err(|_| DomainError::Conflict)?;
        tx.commit().await.map_err(store_error)?;
        Ok(())
    }

    async fn claim_orphan(&self, object_id: AttachmentId) -> DomainResult<bool> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        lock_blob(&mut tx, object_id).await?;
        // A fresh snapshot AFTER the shared publication lock sees the winner's commit.
        let protected: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messaging.attachments WHERE id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_records WHERE object_id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_deletions WHERE id=$1) OR EXISTS(SELECT 1 FROM messaging.audit_attachment_copy WHERE object_id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_intents WHERE id=$1 AND state='uploading' AND expires_at>clock_timestamp())")
            .bind(object_id.0).fetch_one(&mut *tx).await.map_err(store_error)?;
        if protected {
            return Ok(false);
        }
        sqlx::query("INSERT INTO messaging.attachment_blob_intents(id,state,expires_at) VALUES($1,'deleting',clock_timestamp()) ON CONFLICT(id) DO UPDATE SET state='deleting',expires_at=excluded.expires_at")
            .bind(object_id.0).execute(&mut *tx).await.map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(true)
    }

    async fn finish_orphan(&self, object_id: AttachmentId) -> DomainResult<()> {
        sqlx::query(
            "DELETE FROM messaging.attachment_blob_intents WHERE id=$1 AND state='deleting'",
        )
        .bind(object_id.0)
        .execute(self.pool())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn repair_cursor(
        &self,
        backend: &str,
        now: DateTime<Utc>,
    ) -> DomainResult<(DateTime<Utc>, Option<String>)> {
        Ok(sqlx::query_as(
            "SELECT cutoff,cursor FROM messaging.attachment_blob_repair_cursors WHERE backend=$1",
        )
        .bind(backend)
        .fetch_optional(self.pool())
        .await
        .map_err(store_error)?
        .unwrap_or((now - chrono::TimeDelta::hours(24), None)))
    }

    async fn save_repair_cursor(
        &self,
        backend: &str,
        cutoff: DateTime<Utc>,
        cursor: Option<String>,
    ) -> DomainResult<()> {
        if cursor.is_none() {
            sqlx::query("DELETE FROM messaging.attachment_blob_repair_cursors WHERE backend=$1")
                .bind(backend)
                .execute(self.pool())
                .await
                .map_err(store_error)?;
        } else {
            sqlx::query("INSERT INTO messaging.attachment_blob_repair_cursors(backend,cutoff,cursor) VALUES($1,$2,$3) ON CONFLICT(backend) DO UPDATE SET cutoff=excluded.cutoff,cursor=excluded.cursor")
                .bind(backend).bind(cutoff).bind(cursor).execute(self.pool()).await.map_err(store_error)?;
        }
        Ok(())
    }

    async fn put(
        &self,
        attachment: Attachment,
        blob: BlobRecord,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        insert_upload(self, attachment, blob, quota, received_bytes, now).await
    }

    async fn blob_record(&self, id: AttachmentId) -> DomainResult<Option<BlobRecord>> {
        let row: Option<(Option<String>, Option<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT r.backend,r.object_id,r.envelope FROM messaging.attachments a LEFT JOIN messaging.attachment_blob_records r ON r.id=a.id WHERE a.id=$1")
            .bind(id.0).fetch_optional(self.pool()).await.map_err(store_error)?;
        Ok(row.map(|(backend, object_id, envelope)| BlobRecord {
            backend: backend.unwrap_or_else(|| "postgres".into()),
            object_id: AttachmentId(object_id.unwrap_or(id.0)),
            envelope,
        }))
    }

    async fn replace_blob(
        &self,
        id: AttachmentId,
        expected: BlobRecord,
        replacement: BlobRecord,
    ) -> DomainResult<bool> {
        let mut tx = self.pool().begin().await.map_err(store_error)?;
        let live: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM messaging.attachments WHERE id=$1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await
                .map_err(store_error)?;
        if live.is_none() {
            return Ok(false);
        }
        let current: Option<(String, Uuid, Option<String>)> = sqlx::query_as(
            "SELECT backend,object_id,envelope FROM messaging.attachment_blob_records WHERE id=$1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store_error)?;
        let current = current
            .map(|(backend, id, envelope)| BlobRecord {
                backend,
                object_id: AttachmentId(id),
                envelope,
            })
            .unwrap_or_else(|| BlobRecord::postgres(id));
        if current != expected {
            return Ok(false);
        }
        if expected.object_id != replacement.object_id || expected.backend != replacement.backend {
            consume_intent(&mut tx, replacement.object_id).await?;
        }
        sqlx::query("INSERT INTO messaging.attachment_blob_records(id,backend,object_id,envelope) VALUES($1,$2,$3,$4) ON CONFLICT(id) DO UPDATE SET backend=excluded.backend,object_id=excluded.object_id,envelope=excluded.envelope")
            .bind(id.0).bind(&replacement.backend).bind(replacement.object_id.0).bind(&replacement.envelope)
            .execute(&mut *tx).await.map_err(store_error)?;
        if expected.object_id != replacement.object_id || expected.backend != replacement.backend {
            if expected.backend == "postgres" {
                sqlx::query("DELETE FROM messaging.attachment_data WHERE id=$1")
                    .bind(expected.object_id.0)
                    .execute(&mut *tx)
                    .await
                    .map_err(store_error)?;
                sqlx::query("DELETE FROM messaging.attachment_blob_objects WHERE id=$1")
                    .bind(expected.object_id.0)
                    .execute(&mut *tx)
                    .await
                    .map_err(store_error)?;
            } else {
                sqlx::query("INSERT INTO messaging.attachment_blob_deletions(id,backend) VALUES($1,$2) ON CONFLICT DO NOTHING")
                    .bind(expected.object_id.0).bind(expected.backend).execute(&mut *tx).await.map_err(store_error)?;
            }
        }
        tx.commit().await.map_err(store_error)?;
        Ok(true)
    }

    async fn scan_attachments(
        &self,
        after: Option<AttachmentId>,
        limit: u32,
    ) -> DomainResult<Vec<Attachment>> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM messaging.attachments WHERE id>$1 ORDER BY id LIMIT $2"
        ))
        .bind(after.map(|id| id.0).unwrap_or(Uuid::nil()))
        .bind(i64::from(limit.min(1000)))
        .fetch_all(self.pool())
        .await
        .map_err(store_error)?;
        read_all(&rows)
    }

    async fn claim_blob_deletions(
        &self,
        now: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<BlobDeletion>> {
        let lease = Uuid::new_v4();
        let rows: Vec<(Uuid,String,i32)> = sqlx::query_as(
            "WITH due AS (SELECT id FROM messaging.attachment_blob_deletions WHERE next_attempt<=$1 AND NOT EXISTS(SELECT 1 FROM messaging.audit_attachment_copy c WHERE c.object_id=id) ORDER BY next_attempt LIMIT $2 FOR UPDATE SKIP LOCKED) \
             UPDATE messaging.attachment_blob_deletions d SET lease=$3,attempts=least(d.attempts+1,1000000),next_attempt=$1+interval '5 minutes' FROM due WHERE d.id=due.id RETURNING d.id,d.backend,d.attempts")
            .bind(now).bind(i64::from(limit.min(1000))).bind(lease).fetch_all(self.pool()).await.map_err(store_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, backend, attempts)| BlobDeletion {
                object_id: AttachmentId(id),
                backend,
                attempts: attempts as u32,
                lease,
            })
            .collect())
    }

    async fn finish_blob_deletion(
        &self,
        deletion: BlobDeletion,
        success: bool,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        if success {
            sqlx::query("DELETE FROM messaging.attachment_blob_deletions WHERE id=$1 AND lease=$2")
                .bind(deletion.object_id.0)
                .bind(deletion.lease)
                .execute(self.pool())
                .await
                .map_err(store_error)?;
        } else {
            sqlx::query("UPDATE messaging.attachment_blob_deletions SET next_attempt=$3,last_error='store_unavailable' WHERE id=$1 AND lease=$2")
                .bind(deletion.object_id.0).bind(deletion.lease)
                .bind(now + chrono::TimeDelta::seconds(1_i64 << deletion.attempts.min(12)))
                .execute(self.pool()).await.map_err(store_error)?;
        }
        Ok(())
    }

    async fn blob_referenced(&self, object_id: AttachmentId) -> DomainResult<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messaging.attachments WHERE id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_records WHERE object_id=$1) OR EXISTS(SELECT 1 FROM messaging.attachment_blob_deletions WHERE id=$1)")
            .bind(object_id.0).fetch_one(self.pool()).await.map_err(store_error)
    }

    async fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> DomainResult<QuotaUsage> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        quota_usage(&mut conn, user, now).await
    }

    async fn get(&self, id: AttachmentId) -> DomainResult<Option<Attachment>> {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM messaging.attachments WHERE id = $1"
        ))
        .bind(id.0)
        .fetch_optional(self.pool())
        .await
        .map_err(store_error)?;
        row.map(|row| attachment(&row).map_err(store_error))
            .transpose()
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        sqlx::query("DELETE FROM messaging.attachments WHERE id = $1")
            .bind(id.0)
            .execute(self.pool())
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn collect_garbage(&self, now: DateTime<Utc>) -> DomainResult<GcReport> {
        let mut tx = self.begin().await?;
        let conn = tx.conn();
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
            .bind(locks::attachment_gc())
            .fetch_one(&mut *conn)
            .await
            .map_err(store_error)?;
        if !acquired {
            tx.rollback().await?;
            return Ok(GcReport::default());
        }
        let uploads = sqlx::query(
            "DELETE FROM messaging.attachments WHERE claimed_at IS NULL AND created_at <= $1",
        )
        .bind(now - UPLOAD_TTL)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?
        .rows_affected();
        let log_rows = sqlx::query("DELETE FROM messaging.attachment_uploads WHERE at <= $1")
            .bind(now - QUOTA_DAY)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?
            .rows_affected();
        sqlx::query("DELETE FROM messaging.attachment_blob_intents WHERE state='uploading' AND expires_at<clock_timestamp()-interval '24 hours'")
            .execute(&mut *conn).await.map_err(store_error)?;
        tx.commit().await?;
        Ok(GcReport { uploads, log_rows })
    }
}

async fn insert_upload(
    store: &PgStore,
    attachment: Attachment,
    blob: BlobRecord,
    quota: &Quota,
    received_bytes: u64,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let mut tx = store.begin().await?;
    consume_intent(tx.conn(), blob.object_id).await?;
    // The uploader's lock serialises their uploads, so two cannot both pass the quota.
    tx.lock_users(&[attachment.uploader]).await?;
    // Under the lock `user_deleted` takes: an upload racing the account's deletion
    // either commits first (and is deleted with the account) or sees it and stops.
    if tx.is_user_deleted(attachment.uploader).await? {
        return Err(DomainError::UnknownDevice);
    }
    let conn = tx.conn();
    let usage = quota_usage(&mut *conn, attachment.uploader, now).await?;
    check_quota(&usage, quota, received_bytes, now)
        .map_err(|retry_after_s| DomainError::RateLimited { retry_after_s })?;
    sqlx::query(
        "INSERT INTO messaging.attachments (id, uploader_id, media_type, size, width, \
             height, sha256, thumbnail, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(attachment.id.0)
    .bind(attachment.uploader.0)
    .bind(&attachment.media_type)
    .bind(convert::<i64, u64>(attachment.size, "size")?)
    .bind(convert::<i32, u32>(attachment.width, "width")?)
    .bind(convert::<i32, u32>(attachment.height, "height")?)
    .bind(&attachment.sha256)
    .bind(&attachment.thumbnail)
    .bind(attachment.created_at)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query("INSERT INTO messaging.attachment_blob_records(id,backend,object_id,envelope) VALUES($1,$2,$3,$4)")
                .bind(attachment.id.0).bind(blob.backend).bind(blob.object_id.0).bind(blob.envelope)
                .execute(&mut *conn).await.map_err(store_error)?;
    sqlx::query(
        "INSERT INTO messaging.attachment_uploads (user_id, at, bytes) VALUES ($1, $2, $3)",
    )
    .bind(attachment.uploader.0)
    .bind(now)
    .bind(convert::<i64, u64>(received_bytes, "received bytes")?)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    tx.commit().await
}
