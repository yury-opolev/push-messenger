//! The copy rows of attachment bytes in `messaging.audit_attachment_copy` (migration 0029),
//! as message-svc queues them inside the chat transaction.

use chrono::{DateTime, Utc};
use push_audit::record::Day;
use push_domain::{AttachmentId, DomainResult};

use crate::error::store_error;
use crate::store::PgTx;

/// Queues the copy of an attachment stored as an encrypted object. A second call keeps the
/// first row. Nothing is queued for an attachment in the database's own byte store.
const QUEUE: &str = "INSERT INTO messaging.audit_attachment_copy \
    (object_id, attachment_id, subject, day, envelope, sha256, queued_at, next_attempt) \
    SELECT r.object_id, a.id, a.uploader_id, $2, r.envelope, a.sha256, $3, $3 \
    FROM messaging.attachment_blob_records r JOIN messaging.attachments a ON a.id = r.id \
    WHERE r.id = $1 AND r.backend <> 'postgres' AND r.envelope IS NOT NULL \
    ON CONFLICT DO NOTHING";

/// Whether the attachment's object has a row. It reads only `object_id`, the one column that
/// message-svc's role may select.
const QUEUED: &str = "SELECT EXISTS(SELECT 1 FROM messaging.audit_attachment_copy c \
    JOIN messaging.attachment_blob_records r ON r.object_id = c.object_id WHERE r.id = $1)";

const FINISH: &str = "DELETE FROM messaging.audit_attachment_copy WHERE attachment_id = $1";

impl PgTx {
    pub(crate) async fn queue_copy(
        &mut self,
        attachment: AttachmentId,
        day: Day,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        sqlx::query(QUEUE)
            .bind(attachment.0)
            .bind(day.0)
            .bind(at)
            .execute(self.conn())
            .await
            .map_err(store_error)?;
        sqlx::query_scalar(QUEUED)
            .bind(attachment.0)
            .fetch_one(self.conn())
            .await
            .map_err(store_error)
    }

    pub(crate) async fn finish_copy(&mut self, attachment: AttachmentId) -> DomainResult<bool> {
        let done = sqlx::query(FINISH)
            .bind(attachment.0)
            .execute(self.conn())
            .await
            .map_err(store_error)?;
        Ok(done.rows_affected() > 0)
    }
}
