//! The bound of the audit outbox (migration 0023, docs/audit-trail.md).
//!
//! The records that count against `buffer.maxRecords` are counted in
//! `messaging.audit_capacity`, in up to 16 shards. A transaction counts in the shard of its
//! transaction id. Each shard holds a slice of the bound: the bound divided by the shards,
//! and one more for the first shards while a remainder lasts. A shard's waiting records are
//! its queued records less those that deletes freed in `messaging.audit_capacity_freed`.
//! A record whose slice is full is refused, so the sum never passes the bound. A slice can
//! fill before the others, so refusals may start a little before the whole bound waits.
//!
//! A producer locks only its shard's row, first, whether it queues or refuses. It reads the
//! freed counts without a lock; they only grow, so a stale one errs on the safe side. So a
//! chat change never waits on the drain or another shard. The count and a refusal are part
//! of the chat transaction: a change that rolls back counts nothing.

use push_domain::DomainResult;
use sqlx::PgConnection;

use crate::error::store_error;

/// Locks the transaction's shard row, then queues a counted record when its slice of `$6`
/// has room, or else counts the refusal. The first refusal not yet reported also notes the
/// records waiting in every shard and the highest outbox id given, the outage's snapshot.
/// Answers whether the record was queued.
const QUEUE: &str = "\
    WITH shard AS (SELECT (pg_current_xact_id()::text::bigint \
        % least(16, greatest($6, 1)))::smallint AS id), \
    locked AS (SELECT c.shard, \
        c.queued - f.freed < greatest($6, 1) / least(16, greatest($6, 1)) \
            + (c.shard < greatest($6, 1) % least(16, greatest($6, 1)))::int AS fits, \
        c.refused = f.refusals_reported AS fresh \
        FROM messaging.audit_capacity c \
        JOIN messaging.audit_capacity_freed f ON f.shard = c.shard \
        WHERE c.shard = (SELECT id FROM shard) FOR UPDATE OF c), \
    counted AS (UPDATE messaging.audit_capacity c SET \
        queued = c.queued + l.fits::int, refused = c.refused + (NOT l.fits)::int, \
        first_refused_at = CASE WHEN l.fits THEN c.first_refused_at \
            WHEN l.fresh THEN clock_timestamp() \
            ELSE least(coalesce(c.first_refused_at, clock_timestamp()), clock_timestamp()) END, \
        refused_backlog = CASE WHEN NOT l.fits AND l.fresh THEN \
            (SELECT coalesce(sum(a.queued - b.freed), 0) FROM messaging.audit_capacity a \
             JOIN messaging.audit_capacity_freed b ON b.shard = a.shard) \
            ELSE c.refused_backlog END, \
        refused_watermark = CASE WHEN NOT l.fits AND l.fresh THEN \
            coalesce(pg_sequence_last_value('messaging.audit_outbox_id_seq'), 0) \
            ELSE c.refused_watermark END \
        FROM locked l WHERE c.shard = l.shard), \
    queued AS (INSERT INTO messaging.audit_outbox \
        (occurred_at, kind, conversation_id, payload, config_version, capacity_shard) \
        SELECT $1, $2, $3, $4, $5, shard FROM locked WHERE fits) \
    SELECT fits FROM locked";

/// Queues one of the trail's own records, which does not count against the bound.
const QUEUE_OWN: &str = "\
    INSERT INTO messaging.audit_outbox \
    (occurred_at, kind, conversation_id, payload, config_version) \
    VALUES ($1, $2, $3, $4, $5)";

/// Locks the transaction's shard row, as a record of the transaction would.
const LOCK_SHARD: &str = "\
    SELECT 1 FROM messaging.audit_capacity WHERE shard = \
    pg_current_xact_id()::text::bigint % least(16, greatest($1, 1)) FOR UPDATE";

/// Whether the heartbeat holds by the database clock as it reads now, after the shard lock,
/// and the slice of `$1` that this transaction counts in has room.
const ADMITS: &str = "\
    SELECT coalesce((SELECT healthy_until > clock_timestamp() \
        FROM messaging.audit_sink_state), false) \
    AND coalesce((SELECT c.queued - f.freed < greatest($1, 1) / least(16, greatest($1, 1)) \
        + (c.shard < greatest($1, 1) % least(16, greatest($1, 1)))::int \
        FROM messaging.audit_capacity c \
        JOIN messaging.audit_capacity_freed f ON f.shard = c.shard WHERE c.shard = \
        pg_current_xact_id()::text::bigint % least(16, greatest($1, 1))), false)";

/// Like [`ADMITS`], for `$2` records of the transaction: they and the shard's waiting records
/// fit in the first half of its slice of `$1`.
const ROOM: &str = "\
    SELECT coalesce((SELECT healthy_until > clock_timestamp() \
        FROM messaging.audit_sink_state), false) \
    AND coalesce((SELECT c.queued - f.freed + $2 <= (greatest($1, 1) / least(16, greatest($1, 1)) \
        + (c.shard < greatest($1, 1) % least(16, greatest($1, 1)))::int) / 2 \
        FROM messaging.audit_capacity c \
        JOIN messaging.audit_capacity_freed f ON f.shard = c.shard WHERE c.shard = \
        pg_current_xact_id()::text::bigint % least(16, greatest($1, 1))), false)";

/// A record's columns, as the outbox stores them.
pub(crate) struct Row<'record> {
    pub occurred_at: chrono::DateTime<chrono::Utc>,
    pub kind: &'static str,
    pub conversation_id: Option<uuid::Uuid>,
    pub payload: String,
    pub config_version: &'record str,
}

/// Queues `row`, counted against `bound` when there is one: after the shard lock, so the
/// decision and a refusal's snapshot see every record committed before. Whether it was
/// queued.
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
    lock_shard(connection, bound).await?;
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

/// Takes the transaction's shard lock in a statement of its own. The next statement takes a
/// fresh snapshot, so it sees what the producer it waited for committed.
async fn lock_shard(connection: &mut PgConnection, bound: i64) -> DomainResult<()> {
    sqlx::query(LOCK_SHARD)
        .bind(bound)
        .execute(connection)
        .await
        .map_err(store_error)?;
    Ok(())
}

/// Whether `records` more fit in the first half of this transaction's share of `bound`, with
/// the heartbeat alive. It takes the shard lock first, so nothing else counts there until the
/// transaction ends.
pub(crate) async fn has_room(
    connection: &mut PgConnection,
    bound: i64,
    records: i64,
) -> DomainResult<bool> {
    lock_shard(connection, bound).await?;
    sqlx::query_scalar(ROOM)
        .bind(bound)
        .bind(records)
        .fetch_one(connection)
        .await
        .map_err(store_error)
}

/// Whether the sink takes this transaction's records. It takes the shard lock first, so a
/// wait behind another producer is over before the heartbeat is read.
pub(crate) async fn admits(connection: &mut PgConnection, bound: i64) -> DomainResult<bool> {
    lock_shard(connection, bound).await?;
    sqlx::query_scalar(ADMITS)
        .bind(bound)
        .fetch_one(connection)
        .await
        .map_err(store_error)
}
