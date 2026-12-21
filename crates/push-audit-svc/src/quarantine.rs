//! Moving an unreadable outbox row aside, so that it never stalls the drain.
//!
//! A row that holds no valid record cannot be chained. The drainer moves it to
//! `messaging.audit_quarantine` with its raw payload, under the lease, in one transaction. That
//! transaction deletes the row from the outbox, which frees its place in the bound once. It
//! counts the row in `messaging.audit_sink_state` and queues an `outbox.quarantined` record
//! with the row's id and a reason, never its payload. So the trail states the gap, and no row
//! is ever dropped silently.

use chrono::{DateTime, Utc};
use push_audit::Label;
use push_audit::record::Payload;
use push_audit::record::trail::OutboxQuarantined;
use sqlx::{Connection, PgConnection};

use crate::archive::ArchiveError;
use crate::drain::{Drain, DrainError};
use crate::ledger_pg::{failed, leased, settle};
use crate::trail::{Trail, queue};

/// Moves the row into the quarantine table and returns when that happened. `None` when the
/// row is gone already.
const MOVE: &str = "\
    WITH gone AS (DELETE FROM messaging.audit_outbox WHERE id = $1 \
        RETURNING id, occurred_at, kind, conversation_id, payload, config_version, \
        capacity_shard) \
    INSERT INTO messaging.audit_quarantine (id, occurred_at, kind, conversation_id, payload, \
        config_version, capacity_shard, reason, detail, generation, quarantined_at) \
    SELECT id, occurred_at, kind, conversation_id, payload, config_version, capacity_shard, \
        $2, $3, $4, clock_timestamp() FROM gone \
    RETURNING quarantined_at";

/// An outbox row that holds no valid record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub id: i64,
    /// A label for the trail, such as `invalid_json`.
    pub label: &'static str,
    /// The reader's error, kept only in the quarantine table.
    pub reason: String,
}

impl Unreadable {
    /// The unreadable row that stopped a drain step, if that is why it failed.
    pub fn of(error: &anyhow::Error) -> Option<Unreadable> {
        match error.downcast_ref::<DrainError>()? {
            DrainError::Unreadable { id, label, reason } => Some(Unreadable {
                id: *id,
                label,
                reason: reason.clone(),
            }),
            DrainError::Database(_) => None,
        }
    }
}

/// Moves `row` aside under drain `generation`. Returns whether it moved it.
pub async fn move_aside(
    drain: &mut Drain,
    trail: &Trail,
    generation: i64,
    row: &Unreadable,
) -> Result<bool, ArchiveError> {
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = move_in(&mut transaction, trail, generation, row).await;
    let moved = decided.as_ref().is_ok_and(|moved| *moved);
    settle(transaction, decided.map(drop)).await?;
    if moved {
        tracing::error!(
            state = "quarantined",
            row = row.id,
            reason = row.label,
            "an unreadable outbox row was moved to messaging.audit_quarantine; the trail \
             records the gap as outbox.quarantined"
        );
    }
    Ok(moved)
}

async fn move_in(
    transaction: &mut PgConnection,
    trail: &Trail,
    generation: i64,
    row: &Unreadable,
) -> Result<bool, ArchiveError> {
    leased(transaction, generation).await?;
    let moved: Option<DateTime<Utc>> = sqlx::query_scalar(MOVE)
        .bind(row.id)
        .bind(row.label)
        .bind(&row.reason)
        .bind(generation)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(failed)?;
    let Some(now) = moved else {
        return Ok(false);
    };
    sqlx::query(
        "UPDATE messaging.audit_sink_state \
         SET quarantined = quarantined + 1, quarantined_at = $1",
    )
    .bind(now)
    .execute(&mut *transaction)
    .await
    .map_err(failed)?;
    let invalid = |reason: &str| ArchiveError::Invalid(format!("outbox row {}: {reason}", row.id));
    let payload = Payload::OutboxQuarantined(OutboxQuarantined {
        outbox_id: u64::try_from(row.id).map_err(|_| invalid("a negative id"))?,
        reason: Label::parse(row.label).map_err(|_| invalid("an invalid label"))?,
    });
    queue(transaction, &trail.record(now, payload)).await?;
    Ok(true)
}
