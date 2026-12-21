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

mod copy;
pub mod header;
pub mod keys;
pub mod open;
pub mod queue;
pub mod run;
mod source;

use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use uuid::Uuid;

use crate::erasure::KeyError;
use crate::sink::SinkError;
pub use copy::{Copied, copy_one};
pub use keys::CopyKeys;
pub use queue::{CopyQueue, PgCopyQueue};
pub use source::AttachmentSource;

/// Rows that failed this many times are given up on.
const MAX_ATTEMPTS: u32 = 20;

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
    let mut report = CopyReport::default();
    for row in queue.due(limit).await? {
        match copy_one(source, archive, keys, &row).await {
            Ok(Copied::Done) => {
                queue.done(&row).await?;
                report.copied += 1;
            }
            Ok(Copied::SourceMissing) => {
                queue.failed(&row, "source_missing").await?;
                report.failed += 1;
            }
            Err(error) if row.attempts + 1 >= MAX_ATTEMPTS => {
                tracing::error!(error = %error, attachment = %row.attachment_id, "a copy was given up");
                queue.failed(&row, "gave_up").await?;
                report.failed += 1;
            }
            Err(error) => {
                tracing::warn!(error = %error, attachment = %row.attachment_id, "a copy is tried again later");
                queue.retry(&row).await?;
                report.retried += 1;
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
pub(crate) mod tests;
