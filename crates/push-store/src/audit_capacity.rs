//! The bound of the audit outbox (migration 0023, docs/audit-trail.md).
//!
//! The records that count against `buffer.maxRecords` are counted in
//! `messaging.audit_capacity`, in up to 16 shards. A transaction counts in the shard of its
//! transaction id, so all its records lock one shard row, and two transactions never wait on
//! each other's shards in turn. Each shard holds a slice of the bound: the bound divided by
//! the shards, and one more for the first shards while a remainder lasts. A record whose
//! slice is full is refused, so the sum never passes the bound. A slice can fill before the
//! others, so refusals may start a little before the whole bound is reached. The count and a
//! refusal are part of the chat transaction: a change that rolls back counts nothing.

use push_domain::DomainResult;
use sqlx::PgConnection;

use crate::error::store_error;

/// Queues a counted record when its transaction's slice of `$6` has room, or else counts the
/// refusal and the time of the first one. Answers whether the record was queued.
const QUEUE: &str = "\
    WITH shard AS (SELECT (pg_current_xact_id()::text::bigint \
        % least(16, greatest($6, 1)))::smallint AS id), \
    claimed AS (UPDATE messaging.audit_capacity c SET pending = c.pending + 1 FROM shard \
        WHERE c.shard = shard.id AND c.pending < greatest($6, 1) / least(16, greatest($6, 1)) \
        + (c.shard < greatest($6, 1) % least(16, greatest($6, 1)))::int \
        RETURNING c.shard), \
    queued AS (INSERT INTO messaging.audit_outbox \
        (occurred_at, kind, conversation_id, payload, config_version, capacity_shard) \
        SELECT $1, $2, $3, $4, $5, shard FROM claimed), \
    refused AS (UPDATE messaging.audit_refusal r SET refused = r.refused + 1, \
        first_at = least(coalesce(r.first_at, now()), now()) FROM shard \
        WHERE r.shard = shard.id AND NOT EXISTS (SELECT 1 FROM claimed)) \
    SELECT EXISTS (SELECT 1 FROM claimed)";

/// Queues one of the trail's own records, which does not count against the bound.
const QUEUE_OWN: &str = "\
    INSERT INTO messaging.audit_outbox \
    (occurred_at, kind, conversation_id, payload, config_version) \
    VALUES ($1, $2, $3, $4, $5)";

/// Whether the heartbeat holds by the database clock and the slice of `$1` that this
/// transaction counts in has room.
const ADMITS: &str = "\
    SELECT coalesce((SELECT healthy_until > now() FROM messaging.audit_sink_state), false) \
    AND coalesce((SELECT c.pending < greatest($1, 1) / least(16, greatest($1, 1)) \
        + (c.shard < greatest($1, 1) % least(16, greatest($1, 1)))::int \
        FROM messaging.audit_capacity c WHERE c.shard = \
        pg_current_xact_id()::text::bigint % least(16, greatest($1, 1))), false)";

/// A record's columns, as the outbox stores them.
pub(crate) struct Row<'record> {
    pub occurred_at: chrono::DateTime<chrono::Utc>,
    pub kind: &'static str,
    pub conversation_id: Option<uuid::Uuid>,
    pub payload: String,
    pub config_version: &'record str,
}

/// Queues `row`, counted against `bound` when there is one. Whether it was queued.
pub(crate) async fn queue(
    connection: &mut PgConnection,
    row: Row<'_>,
    bound: Option<i64>,
) -> DomainResult<bool> {
    let Some(bound) = bound else {
        sqlx::query(QUEUE_OWN)
            .bind(row.occurred_at)
            .bind(row.kind)
            .bind(row.conversation_id)
            .bind(row.payload)
            .bind(row.config_version)
            .execute(connection)
            .await
            .map_err(store_error)?;
        return Ok(true);
    };
    sqlx::query_scalar(QUEUE)
        .bind(row.occurred_at)
        .bind(row.kind)
        .bind(row.conversation_id)
        .bind(row.payload)
        .bind(row.config_version)
        .bind(bound)
        .fetch_one(connection)
        .await
        .map_err(store_error)
}

pub(crate) async fn admits(connection: &mut PgConnection, bound: i64) -> DomainResult<bool> {
    sqlx::query_scalar(ADMITS)
        .bind(bound)
        .fetch_one(connection)
        .await
        .map_err(store_error)
}
