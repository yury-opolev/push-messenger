//! The queue of copies in the messaging database (`messaging.audit_attachment_copy`,
//! migration 0029). Message-svc adds a row when a message with an attachment is sent. The sink
//! writer reads the due rows, and removes a row once its copy is locked in the archive.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::Payload;
use push_audit::record::trail::AttachmentCopyFailed;
use push_audit::{Hash, Label};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::{CopyError, CopyRow};
use crate::trail::{Trail, queue};

/// How long a row waits at most before it is tried again, in seconds.
const LONGEST_WAIT: f64 = 3600.0;

/// How long a copier owns the rows it took, in seconds. It is longer than the slowest copy of a
/// batch, and a row of a copier that crashed is due again after it.
const LEASE: f64 = 7200.0;

/// Takes the due rows for one copier: no other copier sees them until the lease ends.
const DUE: &str = "UPDATE messaging.audit_attachment_copy SET next_attempt = now() + make_interval(secs => $2) \
    WHERE object_id IN (SELECT object_id FROM messaging.audit_attachment_copy \
    WHERE next_attempt <= now() ORDER BY next_attempt LIMIT $1 FOR UPDATE SKIP LOCKED) \
    RETURNING object_id, attachment_id, subject, day, envelope, sha256, queued_at, attempts";

const DONE: &str = "DELETE FROM messaging.audit_attachment_copy WHERE object_id = $1";

/// Gives rows back to the queue at once.
const RELEASE: &str = "UPDATE messaging.audit_attachment_copy SET next_attempt = now() \
    WHERE object_id = ANY($1)";

const RETRY: &str = "UPDATE messaging.audit_attachment_copy SET attempts = attempts + 1, \
    next_attempt = now() + make_interval(secs => least(power(2, least(attempts, 20)), $2)) \
    WHERE object_id = $1";

/// A due row as the database holds it.
type Row = (
    Uuid,
    Uuid,
    Uuid,
    chrono::NaiveDate,
    String,
    Vec<u8>,
    DateTime<Utc>,
    i32,
);

/// What the copy job needs of the queue of copies.
#[async_trait]
pub trait CopyQueue: Send {
    /// At most `limit` rows that are due now. The rows belong to this copier for a lease.
    async fn due(&mut self, limit: u32) -> Result<Vec<CopyRow>, CopyError>;

    /// Removes a row whose copy is made and locked in.
    async fn done(&mut self, row: &CopyRow) -> Result<(), CopyError>;

    /// Removes a row whose copy cannot be made, and records `attachment.copy_failed`.
    async fn failed(&mut self, row: &CopyRow, reason: &str) -> Result<(), CopyError>;

    /// Puts the row off, for longer after each attempt.
    async fn retry(&mut self, row: &CopyRow) -> Result<(), CopyError>;

    /// Gives back rows that were taken and not settled, so the next pass takes them again.
    async fn release(&mut self, rows: &[CopyRow]) -> Result<(), CopyError>;
}

/// The queue in the messaging database, on the drainer's own connection.
pub struct PgCopyQueue<'connection> {
    pub connection: &'connection mut PgConnection,
    pub trail: &'connection Trail,
}

#[async_trait]
impl CopyQueue for PgCopyQueue<'_> {
    async fn due(&mut self, limit: u32) -> Result<Vec<CopyRow>, CopyError> {
        let rows: Vec<Row> = sqlx::query_as(DUE)
            .bind(i64::from(limit))
            .bind(LEASE)
            .fetch_all(&mut *self.connection)
            .await?;
        rows.into_iter().map(row).collect()
    }

    async fn done(&mut self, row: &CopyRow) -> Result<(), CopyError> {
        sqlx::query(DONE)
            .bind(row.object_id)
            .execute(&mut *self.connection)
            .await?;
        Ok(())
    }

    async fn failed(&mut self, row: &CopyRow, reason: &str) -> Result<(), CopyError> {
        let reason: Label = reason
            .parse()
            .map_err(|_| CopyError::Invalid("a reason is not a label".into()))?;
        let payload = Payload::AttachmentCopyFailed(AttachmentCopyFailed {
            attachment_id: row.attachment_id,
            object: row.object_name(),
            reason,
        });
        let record = self.trail.record(Utc::now(), payload);
        let mut transaction = self.connection.begin().await?;
        sqlx::query(DONE)
            .bind(row.object_id)
            .execute(&mut *transaction)
            .await?;
        queue(&mut transaction, &record).await?;
        Ok(transaction.commit().await?)
    }

    async fn retry(&mut self, row: &CopyRow) -> Result<(), CopyError> {
        sqlx::query(RETRY)
            .bind(row.object_id)
            .bind(LONGEST_WAIT)
            .execute(&mut *self.connection)
            .await?;
        Ok(())
    }

    async fn release(&mut self, rows: &[CopyRow]) -> Result<(), CopyError> {
        let ids: Vec<Uuid> = rows.iter().map(|row| row.object_id).collect();
        sqlx::query(RELEASE)
            .bind(ids)
            .execute(&mut *self.connection)
            .await?;
        Ok(())
    }
}

fn row(
    (object_id, attachment_id, subject, day, envelope, sha256, queued_at, attempts): Row,
) -> Result<CopyRow, CopyError> {
    let digest = <[u8; 32]>::try_from(sha256.as_slice())
        .map_err(|_| CopyError::Invalid("a recorded SHA-256 has 32 bytes".into()))?;
    Ok(CopyRow {
        object_id,
        attachment_id,
        subject,
        day: push_audit::record::Day(day),
        envelope,
        sha256: Hash(digest),
        queued_at: push_audit::record::Timestamp(queued_at),
        attempts: u32::try_from(attempts).unwrap_or(0),
    })
}
