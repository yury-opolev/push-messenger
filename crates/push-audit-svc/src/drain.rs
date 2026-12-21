//! Draining `messaging.audit_outbox` as the role `push_audit_drain`.
//!
//! One drainer runs at a time: it holds a session advisory lock on its own connection, and
//! every read and delete runs on that connection. If the connection drops, the lock goes
//! with it, and the next statement fails, so two drainers never interleave.
//!
//! Ids are handed out before commit, so a row with a lower id may commit after a higher
//! one. The drain therefore reads only rows whose transaction is older than every running
//! transaction: their commit is final, and no earlier row can still appear. Rows are
//! deleted once chained, never skipped by a cursor, so a late commit is drained later.

use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{Connection, Row};

use crate::archive::Queued;

/// The advisory lock key of the single drainer: the bytes of `pushaudt`.
pub const LOCK_KEY: i64 = 0x7075_7368_6175_6474;

/// Rows whose inserting transaction precedes the oldest running one. Transaction ids are
/// 32 bits in `xmin` and wrap around, so they are compared modulo 2^32.
const READY: &str = "\
    SELECT id, payload FROM messaging.audit_outbox \
    WHERE ((xmin::text::bigint \
            - pg_snapshot_xmin(pg_current_snapshot())::text::bigint % 4294967296 \
            + 4294967296) % 4294967296) >= 2147483648 \
    ORDER BY id LIMIT $1";

/// Why the drain stopped.
#[derive(Debug, thiserror::Error)]
pub enum DrainError {
    #[error("the messaging database failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("outbox row {id} does not hold a valid record: {reason}")]
    Unreadable { id: i64, reason: String },
}

/// The drainer's connection to the messaging database.
pub struct Drain {
    connection: PgConnection,
}

impl Drain {
    pub async fn connect(options: &PgConnectOptions) -> Result<Drain, DrainError> {
        Ok(Drain {
            connection: PgConnection::connect_with(options).await?,
        })
    }

    /// Takes the drainer's lock. `false` while another drainer holds it.
    pub async fn try_lock(&mut self) -> Result<bool, DrainError> {
        let locked = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK_KEY)
            .fetch_one(&mut self.connection)
            .await?;
        Ok(locked)
    }

    /// At most `limit` committed records that no running transaction can precede, in id
    /// order.
    pub async fn ready(&mut self, limit: u32) -> Result<Vec<Queued>, DrainError> {
        let rows = sqlx::query(READY)
            .bind(i64::from(limit))
            .fetch_all(&mut self.connection)
            .await?;
        rows.iter()
            .map(|row| {
                let id: i64 = row.try_get("id")?;
                let payload: String = row.try_get("payload")?;
                let record =
                    serde_json::from_str(&payload).map_err(|error| DrainError::Unreadable {
                        id,
                        reason: error.to_string(),
                    })?;
                Ok(Queued { id, record })
            })
            .collect()
    }

    /// Deletes rows whose records are chained.
    pub async fn remove(&mut self, ids: &[i64]) -> Result<u64, DrainError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let deleted = sqlx::query("DELETE FROM messaging.audit_outbox WHERE id = ANY($1)")
            .bind(ids)
            .execute(&mut self.connection)
            .await?;
        Ok(deleted.rows_affected())
    }

    pub async fn close(self) -> Result<(), DrainError> {
        Ok(self.connection.close().await?)
    }
}
