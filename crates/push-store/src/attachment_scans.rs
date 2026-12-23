//! Content scans in PostgreSQL (migration 0034): the files that wait for a verdict are leased
//! to one worker, and the bytes of quarantined files are released to the deletion queue.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{Attachment, AttachmentId, DomainResult, ScanState, ScanTx};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::attachments::{COLUMNS, read_all};
use crate::error::store_error;
use crate::store::PgTx;

/// Moves the scan state of `id` from the first state of `change` to the second, at `at`, when it
/// still is the first and may become the second. The row as it is then, read under the lock the
/// update takes, so it shows a claim that committed just before; none when nothing moved.
pub(crate) async fn set_state<'e>(
    executor: impl PgExecutor<'e>,
    id: AttachmentId,
    change: (ScanState, ScanState),
    at: DateTime<Utc>,
) -> DomainResult<Option<Attachment>> {
    let (from, to) = change;
    if !from.may_become(to) {
        return Ok(None);
    }
    let rows = sqlx::query(&format!(
        "UPDATE messaging.attachments SET scan_state = $3, scanned_at = $4 \
         WHERE id = $1 AND scan_state = $2 RETURNING {COLUMNS}"
    ))
    .bind(id.0)
    .bind(from.code())
    .bind(to.code())
    .bind(at)
    .fetch_all(executor)
    .await
    .map_err(store_error)?;
    Ok(read_all(&rows)?.pop())
}

#[async_trait]
impl ScanTx for PgTx {
    async fn set_scan_state(
        &mut self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<Option<Attachment>> {
        set_state(self.conn(), id, (from, to), at).await
    }
}
/// Leases up to `limit` pending files, oldest first, until `now + lease`. Another worker's
/// leased file is skipped, not waited for.
pub(crate) async fn claim_pending(
    pool: &PgPool,
    now: DateTime<Utc>,
    lease: TimeDelta,
    limit: u32,
) -> DomainResult<Vec<Attachment>> {
    let rows = sqlx::query(&format!(
        "WITH due AS (SELECT id FROM messaging.attachments WHERE scan_state = 1 \
         AND (scan_lease_until IS NULL OR scan_lease_until <= $1) \
         ORDER BY created_at, id LIMIT $2 FOR UPDATE SKIP LOCKED), \
         taken AS (UPDATE messaging.attachments a SET scan_lease_until = $3 FROM due \
         WHERE a.id = due.id RETURNING a.id) \
         SELECT {COLUMNS} FROM messaging.attachments \
         WHERE id IN (SELECT id FROM taken) ORDER BY created_at, id"
    ))
    .bind(now)
    .bind(i64::from(limit.min(1000)))
    .bind(now + lease)
    .fetch_all(pool)
    .await
    .map_err(store_error)?;
    read_all(&rows)
}

/// Marks up to `limit` quarantined files whose verdict came at or before `scanned_before`,
/// drops the records of their bytes and queues the objects for deletion. The queue waits for
/// an audit copy of an object; a PostgreSQL object, which is never copied, goes at once.
pub(crate) async fn release_quarantined(
    pool: &PgPool,
    scanned_before: DateTime<Utc>,
    limit: u32,
) -> DomainResult<Vec<AttachmentId>> {
    let released: Vec<Uuid> = sqlx::query_scalar(
        "WITH due AS (SELECT id FROM messaging.attachments WHERE scan_state = 3 \
         AND bytes_released_at IS NULL AND scanned_at <= $1 \
         ORDER BY scanned_at, id LIMIT $2 FOR UPDATE SKIP LOCKED), \
         marked AS (UPDATE messaging.attachments a SET bytes_released_at = clock_timestamp() \
         FROM due WHERE a.id = due.id RETURNING a.id), \
         dropped AS (DELETE FROM messaging.attachment_blob_records r USING marked \
         WHERE r.id = marked.id RETURNING r.backend, r.object_id), \
         queued AS (INSERT INTO messaging.attachment_blob_deletions(id, backend) \
         SELECT object_id, backend FROM dropped WHERE backend <> 'postgres' \
         ON CONFLICT DO NOTHING), \
         purged AS (DELETE FROM messaging.attachment_blob_objects o USING dropped \
         WHERE dropped.backend = 'postgres' AND o.id = dropped.object_id) \
         SELECT id FROM marked ORDER BY id",
    )
    .bind(scanned_before)
    .bind(i64::from(limit.min(1000)))
    .fetch_all(pool)
    .await
    .map_err(store_error)?;
    Ok(released.into_iter().map(AttachmentId).collect())
}
