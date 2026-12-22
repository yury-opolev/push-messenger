//! File metadata and storage accounting in PostgreSQL (migration 0032).

use async_trait::async_trait;
use push_domain::{
    AttachmentFileStore, AttachmentId, AttachmentKind, DomainResult, FileMeta, ScanState, UserId,
};
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::error::store_error;
use crate::store::PgStore;

fn file_meta(row: &PgRow) -> DomainResult<FileMeta> {
    let kind: i16 = row.try_get("kind").map_err(store_error)?;
    let scan: i16 = row.try_get("scan_state").map_err(store_error)?;
    Ok(FileMeta {
        kind: AttachmentKind::try_from(kind)?,
        file_name: row.try_get("file_name").map_err(store_error)?,
        scan_state: ScanState::try_from(scan)?,
        upload_sha256: row.try_get("upload_sha256").map_err(store_error)?,
    })
}

#[async_trait]
impl AttachmentFileStore for PgStore {
    async fn storage_used(&self, user: UserId) -> DomainResult<u64> {
        let used: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(size), 0)::bigint FROM messaging.attachments WHERE uploader_id = $1",
        )
        .bind(user.0)
        .fetch_one(self.pool())
        .await
        .map_err(store_error)?;
        Ok(used.unsigned_abs())
    }

    async fn file_meta(&self, id: AttachmentId) -> DomainResult<Option<FileMeta>> {
        let row = sqlx::query(
            "SELECT kind, file_name, scan_state, upload_sha256 FROM messaging.attachments WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(self.pool())
        .await
        .map_err(store_error)?;
        row.as_ref().map(file_meta).transpose()
    }

    async fn set_file_meta(&self, id: AttachmentId, meta: FileMeta) -> DomainResult<bool> {
        let done = sqlx::query(
            "UPDATE messaging.attachments SET kind = $2, file_name = $3, scan_state = $4, \
             upload_sha256 = $5 WHERE id = $1",
        )
        .bind(id.0)
        .bind(meta.kind.code())
        .bind(meta.file_name)
        .bind(meta.scan_state.code())
        .bind(meta.upload_sha256)
        .execute(self.pool())
        .await
        .map_err(store_error)?;
        Ok(done.rows_affected() == 1)
    }

    async fn set_scan_state(&self, id: AttachmentId, state: ScanState) -> DomainResult<bool> {
        let done = sqlx::query("UPDATE messaging.attachments SET scan_state = $2 WHERE id = $1")
            .bind(id.0)
            .bind(state.code())
            .execute(self.pool())
            .await
            .map_err(store_error)?;
        Ok(done.rows_affected() == 1)
    }
}
