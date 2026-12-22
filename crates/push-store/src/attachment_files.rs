//! File metadata, storage limits and storage accounting in PostgreSQL (migration 0032).

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use push_domain::attachments::QUOTA_DAY;
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentKind, DomainError, DomainResult,
    FileMeta, FileUpload, Quota, ScanState, Store, Tx, UserId, check_quota,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

use crate::attachment_scans as scans;
use crate::attachments::{consume_intent, convert, quota_usage};
use crate::error::store_error;
use crate::store::PgStore;
use crate::upload_sessions::close_completed;

pub(crate) fn file_meta(row: &PgRow) -> DomainResult<FileMeta> {
    let kind: i16 = row.try_get("kind").map_err(store_error)?;
    let scan: i16 = row.try_get("scan_state").map_err(store_error)?;
    Ok(FileMeta {
        kind: AttachmentKind::try_from(kind)?,
        file_name: row.try_get("file_name").map_err(store_error)?,
        scan_state: ScanState::try_from(scan)?,
        upload_sha256: row.try_get("upload_sha256").map_err(store_error)?,
    })
}

pub(crate) async fn storage_used(conn: &mut PgConnection, user: UserId) -> DomainResult<u64> {
    let used: i64 = sqlx::query_scalar(
        "SELECT (COALESCE((SELECT SUM(size) FROM messaging.attachments WHERE uploader_id = $1), 0) \
         + COALESCE((SELECT SUM(declared_size) FROM messaging.attachment_upload_sessions \
         WHERE user_id = $1), 0))::bigint",
    )
    .bind(user.0)
    .fetch_one(conn)
    .await
    .map_err(store_error)?;
    Ok(used.unsigned_abs())
}

/// File bytes received in the last 24 hours, from the upload log: deleting a file keeps them.
async fn file_bytes_last_day(
    conn: &mut PgConnection,
    user: UserId,
    now: DateTime<Utc>,
) -> DomainResult<u64> {
    let received: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(bytes), 0)::bigint FROM messaging.attachment_uploads \
         WHERE user_id = $1 AND kind = $2 AND at > $3",
    )
    .bind(user.0)
    .bind(AttachmentKind::File.code())
    .bind(now - QUOTA_DAY)
    .fetch_one(conn)
    .await
    .map_err(store_error)?;
    Ok(received.unsigned_abs())
}

async fn insert_row(conn: &mut PgConnection, upload: &FileUpload) -> DomainResult<()> {
    let (attachment, meta) = (&upload.attachment, &upload.meta);
    sqlx::query(
        "INSERT INTO messaging.attachments (id, uploader_id, media_type, size, width, height, \
         sha256, thumbnail, created_at, kind, file_name, scan_state, upload_sha256) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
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
    .bind(meta.kind.code())
    .bind(&meta.file_name)
    .bind(meta.scan_state.code())
    .bind(&meta.upload_sha256)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "INSERT INTO messaging.attachment_blob_records(id,backend,object_id,envelope) \
         VALUES($1,$2,$3,$4)",
    )
    .bind(attachment.id.0)
    .bind(&upload.blob.backend)
    .bind(upload.blob.object_id.0)
    .bind(&upload.blob.envelope)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// Stores the upload when the quotas and storage limits allow it, in one transaction under
/// the uploader's lock, so two uploads cannot both pass the same limit.
pub(crate) async fn put_file(
    store: &PgStore,
    upload: FileUpload,
    quota: &Quota,
    received_bytes: u64,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let uploader = upload.attachment.uploader;
    let mut tx = store.begin().await?;
    consume_intent(tx.conn(), upload.blob.object_id).await?;
    tx.lock_users(&[uploader]).await?;
    // Under the lock `user_deleted` takes: an upload racing the account's deletion
    // either commits first (and is deleted with the account) or sees it and stops.
    if tx.is_user_deleted(uploader).await? {
        return Err(DomainError::UnknownDevice);
    }
    let conn = tx.conn();
    if let Some(session) = upload.session {
        close_completed(&mut *conn, session, uploader).await?;
    }
    let usage = quota_usage(&mut *conn, uploader, now).await?;
    check_quota(&usage, quota, received_bytes, now)
        .map_err(|retry_after_s| DomainError::RateLimited { retry_after_s })?;
    let used = storage_used(&mut *conn, uploader).await?;
    let received = file_bytes_last_day(&mut *conn, uploader, now).await?;
    upload.check_limits(used, received)?;
    insert_row(&mut *conn, &upload).await?;
    sqlx::query(
        "INSERT INTO messaging.attachment_uploads (user_id, at, bytes, kind) VALUES ($1, $2, $3, $4)",
    )
    .bind(uploader.0)
    .bind(now)
    .bind(convert::<i64, u64>(received_bytes, "received bytes")?)
    .bind(upload.meta.kind.code())
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    tx.commit().await
}

#[async_trait]
impl AttachmentFileStore for PgStore {
    async fn storage_used(&self, user: UserId) -> DomainResult<u64> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        storage_used(&mut conn, user).await
    }

    async fn file_meta(&self, id: AttachmentId) -> DomainResult<Option<FileMeta>> {
        let row = sqlx::query(
            "SELECT kind, file_name, scan_state, upload_sha256 FROM messaging.attachments \
             WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(self.pool())
        .await
        .map_err(store_error)?;
        row.as_ref().map(file_meta).transpose()
    }

    async fn put_file(
        &self,
        upload: FileUpload,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        put_file(self, upload, quota, received_bytes, now).await
    }

    async fn set_scan_state(
        &self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        if !from.may_become(to) {
            return Ok(false);
        }
        let done = sqlx::query(
            "UPDATE messaging.attachments SET scan_state = $3, scanned_at = $4 \
             WHERE id = $1 AND scan_state = $2",
        )
        .bind(id.0)
        .bind(from.code())
        .bind(to.code())
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(store_error)?;
        Ok(done.rows_affected() == 1)
    }

    async fn claim_pending_scans(
        &self,
        now: DateTime<Utc>,
        lease: TimeDelta,
        limit: u32,
    ) -> DomainResult<Vec<Attachment>> {
        scans::claim_pending(self.pool(), now, lease, limit).await
    }

    async fn release_quarantined(
        &self,
        scanned_before: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<AttachmentId>> {
        scans::release_quarantined(self.pool(), scanned_before, limit).await
    }
}
