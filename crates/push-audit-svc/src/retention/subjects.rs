//! The accounts that were deleted: the trail's marks and the tombstones of message-svc, merged
//! into `messaging.audit_deleted_subject`. The earliest time wins.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::Timestamp;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

use crate::drain::{Drain, DrainError};

const MERGE_TOMBSTONES: &str = "INSERT INTO messaging.audit_deleted_subject \
        (subject, deleted_at, source) \
    SELECT user_id, deleted_at, 'tombstone' FROM messaging.deleted_user \
    ON CONFLICT (subject) DO UPDATE \
    SET deleted_at = EXCLUDED.deleted_at, source = EXCLUDED.source \
    WHERE EXCLUDED.deleted_at < messaging.audit_deleted_subject.deleted_at";
const MERGE_MARKS: &str = "INSERT INTO messaging.audit_deleted_subject \
        (subject, deleted_at, source) \
    SELECT user_id, marked_at, 'mark' FROM messaging.audit_deleted_account \
    ON CONFLICT (subject) DO UPDATE \
    SET deleted_at = EXCLUDED.deleted_at, source = EXCLUDED.source \
    WHERE EXCLUDED.deleted_at < messaging.audit_deleted_subject.deleted_at";

/// Why the deleted accounts cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum SubjectError {
    #[error("the deleted accounts cannot be read: {0}")]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Connect(#[from] DrainError),
}

/// When an account was deleted.
#[async_trait]
pub trait Deleted: Send {
    /// The time `subject` was deleted, or `None` for an account that is not deleted.
    async fn deleted_at(&mut self, subject: Uuid) -> Result<Option<Timestamp>, SubjectError>;
}

/// The deleted accounts in the messaging database, as the drain role reads them.
pub struct PgDeleted {
    connection: PgConnection,
}

impl PgDeleted {
    pub async fn connect(options: &PgConnectOptions) -> Result<PgDeleted, SubjectError> {
        let drain = Drain::connect(options).await?;
        Ok(PgDeleted {
            connection: drain.connection,
        })
    }
}

#[async_trait]
impl Deleted for PgDeleted {
    async fn deleted_at(&mut self, subject: Uuid) -> Result<Option<Timestamp>, SubjectError> {
        let at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT deleted_at FROM messaging.audit_deleted_subject WHERE subject = $1",
        )
        .bind(subject)
        .fetch_optional(&mut self.connection)
        .await?;
        Ok(at.map(Timestamp))
    }
}

/// Merges the marks and the tombstones into the deleted accounts. Returns how many rows it
/// added or moved earlier.
pub async fn merge(connection: &mut PgConnection) -> Result<u64, SubjectError> {
    let mut changed = 0;
    for statement in [MERGE_TOMBSTONES, MERGE_MARKS] {
        changed += sqlx::query(statement)
            .execute(&mut *connection)
            .await?
            .rows_affected();
    }
    Ok(changed)
}

/// Every deleted account and the time it was deleted.
pub async fn all(connection: &mut PgConnection) -> Result<Vec<(Uuid, Timestamp)>, SubjectError> {
    let rows: Vec<(Uuid, DateTime<Utc>)> =
        sqlx::query_as("SELECT subject, deleted_at FROM messaging.audit_deleted_subject")
            .fetch_all(connection)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(subject, at)| (subject, Timestamp(at)))
        .collect())
}
