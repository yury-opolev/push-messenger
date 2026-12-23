//! The copy of attachment bytes (docs/audit-trail.md, "Attachments"). With `attachments:
//! bytes`, message-svc queues a copy when a message with an attachment is sent, and the
//! record of the send names the archive object that will hold it. [`copy_due`] makes the
//! copies: it reads the encrypted object from the attachment store, wraps its data key again
//! for the trail (or for the sender's data key, with `erasure: cryptoShred`), and writes the
//! bytes unchanged into the locked archive. Only then is the row removed, so the byte garbage
//! collector of message-svc never frees an object whose copy is missing.
//!
//! Push-audit holds the attachment key only to unwrap. A copy that cannot be made, because
//! the attachment store lost the object or the job gave up, is recorded as
//! `attachment.copy_failed` and its row is removed.

mod archived;
mod copy;
pub mod header;
pub mod keys;
pub mod open;
pub mod queue;
pub mod run;
mod source;
mod stream;
mod tap;

use std::sync::atomic::{AtomicU64, Ordering};

use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use uuid::Uuid;

use crate::erasure::KeyError;
use crate::sink::SinkError;
pub use copy::{Copied, copy_one};
pub use keys::CopyKeys;
pub use queue::{CopyQueue, PgCopyQueue};
pub use source::{AttachmentSource, Live, SourceSettings};

/// Why a copy cannot be made now.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    #[error("the queue of copies failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("the archive failed: {0}")]
    Archive(#[from] SinkError),
    #[error("the attachment store or its key failed: {0}")]
    Source(#[from] push_domain::DomainError),
    #[error(transparent)]
    Keys(#[from] KeyError),
    #[error("a copy is not valid: {0}")]
    Invalid(String),
    #[error("{0} exists and holds other bytes")]
    Differs(String),
    #[error("the record of a failed copy cannot be queued: {0}")]
    Record(#[from] crate::archive::ArchiveError),
}

impl CopyError {
    /// The reason for a failure that no retry can mend: the row itself is not valid, or the
    /// archive holds another object under the name. Every other failure is an outage that
    /// ends by itself, so the row stays and is tried again.
    fn permanent(&self) -> Option<&'static str> {
        match self {
            CopyError::Invalid(_) => Some("invalid_row"),
            CopyError::Differs(_) => Some("object_differs"),
            _ => None,
        }
    }
}

/// A queued copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyRow {
    /// The object that holds the bytes.
    pub object_id: Uuid,
    pub attachment_id: Uuid,
    /// The account that sent the attachment.
    pub subject: Uuid,
    /// The day of the record that names the archive object.
    pub day: Day,
    /// The envelope of the object, as JSON.
    pub envelope: String,
    /// The SHA-256 of the plain bytes.
    pub sha256: Hash,
    pub queued_at: Timestamp,
    pub attempts: u32,
}

impl CopyRow {
    /// The archive object that holds the copy: the name the record of the send gave it.
    pub fn object_name(&self) -> String {
        format!("attachments/{}/{}", self.day, self.attachment_id)
    }
}

/// What one run of [`copy_due`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyReport {
    pub copied: u32,
    /// Rows removed with an `attachment.copy_failed` record.
    pub failed: u32,
    /// Rows put off to be tried again.
    pub retried: u32,
}

/// Copies the rows of `queue` that are due, at most `limit`.
pub async fn copy_due(
    queue: &mut dyn CopyQueue,
    source: &AttachmentSource,
    archive: &crate::sink::TrailStore,
    keys: &CopyKeys,
    limit: u32,
) -> Result<CopyReport, CopyError> {
    let rows = queue.due(limit).await?;
    copy_rows(queue, rows, source, archive, keys).await
}

/// Copies `rows`, which `queue` gave as due, and settles each in the queue. When the queue
/// fails, the rows not settled are given back so that the next pass takes them.
pub async fn copy_rows(
    queue: &mut dyn CopyQueue,
    rows: Vec<CopyRow>,
    source: &AttachmentSource,
    archive: &crate::sink::TrailStore,
    keys: &CopyKeys,
) -> Result<CopyReport, CopyError> {
    let mut report = CopyReport::default();
    for (index, row) in rows.iter().enumerate() {
        let copied = copy_one(source, archive, keys, row).await;
        if let Err(error) = settle(queue, row, copied, &mut report).await {
            let _ = queue.release(&rows[index..]).await;
            return Err(error);
        }
    }
    Ok(report)
}

/// Settles `row` in the queue as `copied` says.
async fn settle(
    queue: &mut dyn CopyQueue,
    row: &CopyRow,
    copied: Result<Copied, CopyError>,
    report: &mut CopyReport,
) -> Result<(), CopyError> {
    match copied {
        Ok(Copied::Done) => {
            queue.done(row).await?;
            report.copied += 1;
        }
        Ok(Copied::SourceMissing) => {
            queue.failed(row, "source_missing").await?;
            report.failed += 1;
        }
        Err(error) => match error.permanent() {
            Some(reason) => {
                tracing::error!(error = %error, attachment = %row.attachment_id, "a copy is given up");
                queue.failed(row, reason).await?;
                report.failed += 1;
            }
            None => {
                note_retry(&error, row);
                queue.retry(row).await?;
                report.retried += 1;
            }
        },
    }
    Ok(())
}

/// Logs a copy that is tried again. An object with a second version is never mended by a retry,
/// so it is an error and is counted for an alert.
fn note_retry(error: &CopyError, row: &CopyRow) {
    if matches!(error, CopyError::Archive(SinkError::Shadowed(_))) {
        SHADOWED.fetch_add(1, Ordering::Relaxed);
        tracing::error!(error = %error, attachment = %row.attachment_id, "a copy has a second version in the archive; an operator must look at it");
    } else {
        tracing::warn!(error = %error, attachment = %row.attachment_id, "a copy is tried again later");
    }
}

static SHADOWED: AtomicU64 = AtomicU64::new(0);

/// How many times this process found a copy with a second version in the archive.
pub fn shadowed_total() -> u64 {
    SHADOWED.load(Ordering::Relaxed)
}
#[cfg(test)]
pub(crate) mod tests;
