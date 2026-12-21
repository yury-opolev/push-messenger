//! Draining `messaging.audit_outbox` as the role `push_audit_drain`.
//!
//! One drainer runs at a time. It holds a session advisory lock on its own connection, and
//! every read and delete runs on that connection. Taking the lock raises the generation of
//! the drain lease. The drainer is also the ledger (`crate::ledger_pg`): it acknowledges
//! parts and finalizes days only while the lease still has its generation. So a drainer that
//! lost its lock, even with an upload in flight, can never acknowledge it or finalize a day.
//!
//! The order is snapshot-eligible, not id order. Ids are taken before commit, so a row with
//! a lower id may commit after a higher one. The drain reads only rows whose transaction is
//! older than every running transaction: their commit is final. Among those it goes by id.
//! A row that commits late is drained in a later batch, after rows with higher ids. So ids
//! may go down along the chain, and the chain's order is the one that counts. Rows are
//! deleted once chained and never skipped by a cursor. A row that holds no valid record stops
//! the batch; the run loop moves it aside (`crate::quarantine`).

use push_audit::canonical_json;
use push_audit::record::AuditRecord;
use serde_json::error::Category;
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{Connection, Row};

use crate::archive::Queued;

/// The advisory lock key of the single drainer: the bytes of `pushaudt`.
pub const LOCK_KEY: i64 = 0x7075_7368_6175_6474;

/// Rows whose inserting transaction precedes the oldest running one, compared as full
/// 64-bit transaction ids. Rows queued before `xact_id` existed committed long ago.
const READY: &str = "\
    SELECT id, payload FROM messaging.audit_outbox \
    WHERE xact_id IS NULL OR xact_id < pg_snapshot_xmin(pg_current_snapshot()) \
    ORDER BY id LIMIT $1";

/// Raises the lease's generation and returns it.
const LEASE: &str = "\
    INSERT INTO messaging.audit_drain_lease (generation) VALUES (1) \
    ON CONFLICT (singleton) DO UPDATE \
    SET generation = messaging.audit_drain_lease.generation + 1, acquired_at = now() \
    RETURNING generation";

/// Why the drain stopped.
#[derive(Debug, thiserror::Error)]
pub enum DrainError {
    #[error("the messaging database failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("outbox row {id} does not hold a valid record ({label}): {reason}")]
    Unreadable {
        id: i64,
        /// Why, as a label for the trail: `invalid_json`, `invalid_record` or `not_canonical`.
        label: &'static str,
        /// The reader's full error, for the operator only.
        reason: String,
    },
}

/// The drainer's connection to the messaging database.
pub struct Drain {
    pub(crate) connection: PgConnection,
}

impl Drain {
    pub async fn connect(options: &PgConnectOptions) -> Result<Drain, DrainError> {
        Ok(Drain {
            connection: PgConnection::connect_with(options).await?,
        })
    }

    /// Takes the drainer's lock and a new lease generation. `None` while another drainer
    /// holds the lock.
    pub async fn try_lock(&mut self) -> Result<Option<i64>, DrainError> {
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK_KEY)
            .fetch_one(&mut self.connection)
            .await?;
        if !locked {
            return Ok(None);
        }
        let generation = sqlx::query_scalar(LEASE)
            .fetch_one(&mut self.connection)
            .await?;
        Ok(Some(generation))
    }

    /// At most `limit` committed records that no running transaction can precede, by id.
    pub async fn ready(&mut self, limit: u32) -> Result<Vec<Queued>, DrainError> {
        let rows = sqlx::query(READY)
            .bind(i64::from(limit))
            .fetch_all(&mut self.connection)
            .await?;
        rows.iter()
            .map(|row| {
                let id: i64 = row.try_get("id")?;
                let payload: String = row.try_get("payload")?;
                let record = read_record(&payload)
                    .map_err(|(label, reason)| DrainError::Unreadable { id, label, reason })?;
                Ok(Queued { id, record })
            })
            .collect()
    }

    pub async fn close(self) -> Result<(), DrainError> {
        Ok(self.connection.close().await?)
    }
}

/// The record of an outbox row, or why it is not one: a label for the trail and the error.
/// A record must also have a canonical form, or it could not be chained.
fn read_record(payload: &str) -> Result<AuditRecord, (&'static str, String)> {
    let record: AuditRecord = serde_json::from_str(payload).map_err(|error| {
        let label = match error.classify() {
            Category::Data => "invalid_record",
            _ => "invalid_json",
        };
        (label, error.to_string())
    })?;
    let value =
        serde_json::to_value(&record).map_err(|error| ("invalid_record", error.to_string()))?;
    canonical_json(&value).map_err(|error| ("not_canonical", error.to_string()))?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use push_audit::AuditConfig;
    use push_audit::record::Payload;
    use push_audit::record::trail::ConfigApplied;
    use serde_json::json;

    use super::*;
    use crate::trail::Trail;

    fn settings(settings: serde_json::Value) -> String {
        let payload = Payload::ConfigApplied(ConfigApplied {
            settings,
            previous_version: None,
        });
        let record = Trail::of(&AuditConfig::default()).record(Utc::now(), payload);
        serde_json::to_string(&record).unwrap()
    }

    #[test]
    fn a_row_is_a_record_only_when_it_reads_and_has_a_canonical_form() {
        let label = |payload: &str| read_record(payload).err().map(|(label, _)| label);

        assert_eq!(label("not a record"), Some("invalid_json"));
        assert_eq!(label("{\"v\":\"no record\"}"), Some("invalid_record"));
        assert_eq!(
            label(&settings(json!({ "ratio": 1.5 }))),
            Some("not_canonical")
        );
        assert_eq!(label(&settings(json!({ "count": 2 }))), None);
    }
}
