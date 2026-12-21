//! The sink writer's row in `messaging.audit_sink_state`: its heartbeat and the outages it
//! reports (docs/audit-trail.md, "Heartbeat and outages").
//!
//! Each change runs in one transaction on the drainer's connection. It locks the lease row
//! and checks the generation first, then locks the state row. So only the current drainer
//! writes the heartbeat. Times come from the database clock, as message-svc reads them.
//!
//! An outage episode opens when the drainer finds its heartbeat expired, or finds refused
//! records. It looks at the start of each session and before each cycle, so before it
//! acknowledges any row. It notes the start, the counted records waiting then, and the
//! highest outbox id then: the watermark. The episode closes once no row up to the
//! watermark waits. In that transaction the drainer takes the refusals and queues one
//! `sink.outage` record.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use push_audit::record::trail::SinkOutage;
use push_audit::record::{Payload, Timestamp};
use sqlx::{Connection, PgConnection, Row};

use crate::archive::ArchiveError;
use crate::drain::Drain;
use crate::ledger_pg::{failed, leased, settle};
use crate::trail::{Trail, queue};

/// The counted records waiting, and the highest outbox id.
const BACKLOG: &str = "SELECT (SELECT coalesce(sum(c.queued - f.freed), 0)::bigint \
    FROM messaging.audit_capacity c \
    JOIN messaging.audit_capacity_freed f ON f.shard = c.shard), \
    (SELECT coalesce(max(id), 0) FROM messaging.audit_outbox)";

/// The refusals not yet reported, the first of them, and the snapshots that the first
/// refusal of each shard took: the most records waiting and the highest outbox id. A first
/// refusal from before the last report is stale, so the report's time bounds it.
const REFUSALS: &str = "SELECT coalesce(sum(c.refused - f.refusals_reported), 0)::bigint, \
    min(greatest(c.first_refused_at, f.reported_at)) \
        FILTER (WHERE c.refused > f.refusals_reported), \
    coalesce(max(c.refused_backlog) FILTER (WHERE c.refused > f.refusals_reported), 0), \
    coalesce(max(c.refused_watermark) FILTER (WHERE c.refused > f.refusals_reported), 0) \
    FROM messaging.audit_capacity c \
    JOIN messaging.audit_capacity_freed f ON f.shard = c.shard";

/// Marks the refusals counted now as reported, without locking a producer's row, and
/// answers how many there were and the first. Only the drainer writes the reported counts.
const TAKE: &str = "WITH taken AS (UPDATE messaging.audit_capacity_freed f \
    SET refusals_reported = s.refused, reported_at = clock_timestamp() \
    FROM (SELECT c.shard, c.refused, c.first_refused_at, r.refusals_reported AS before, \
        r.reported_at AS before_at FROM messaging.audit_capacity c \
        JOIN messaging.audit_capacity_freed r ON r.shard = c.shard) s \
    WHERE f.shard = s.shard AND s.refused > s.before \
    RETURNING s.refused - s.before AS refused, \
        greatest(s.first_refused_at, s.before_at) AS first_at) \
    SELECT coalesce(sum(refused), 0)::bigint, min(first_at) FROM taken";

/// Whether an outage may be due: none is open, and the heartbeat expired or refusals wait.
const DUE: &str = "SELECT coalesce((SELECT outage_since IS NULL \
    AND (healthy_until < clock_timestamp() OR EXISTS (SELECT 1 \
        FROM messaging.audit_capacity c \
        JOIN messaging.audit_capacity_freed f ON f.shard = c.shard \
        WHERE c.refused > f.refusals_reported)) \
    FROM messaging.audit_sink_state), true)";

/// One heartbeat of the drainer that holds `generation`.
#[derive(Clone, Copy, Debug)]
pub struct Beat {
    pub generation: i64,
    /// How long the heartbeat holds.
    pub healthy_for: Duration,
}

/// The state row as the drainer reads it, with the database's time.
#[derive(Clone, Copy, Debug)]
struct State {
    now: DateTime<Utc>,
    healthy_until: Option<DateTime<Utc>>,
    outage: Option<Episode>,
}

/// An open outage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Episode {
    since: DateTime<Utc>,
    buffered: i64,
    watermark: i64,
}

/// The refusals taken for a record, or seen for an alert.
#[derive(Clone, Copy, Debug, Default)]
struct Refusals {
    refused: i64,
    first_at: Option<DateTime<Utc>>,
}

/// The refusals not reported yet, with the snapshot their first ones took.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    refusals: Refusals,
    backlog: i64,
    watermark: i64,
}

/// At the start of a session and before each cycle, so before it acknowledges anything:
/// opens an outage when the last heartbeat expired or refusals wait, with the records
/// waiting then. One read when nothing is due.
pub async fn notice(drain: &mut Drain, generation: i64) -> Result<(), ArchiveError> {
    let due: bool = sqlx::query_scalar(DUE)
        .fetch_one(&mut drain.connection)
        .await
        .map_err(failed)?;
    if !due {
        return Ok(());
    }
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = notice_in(&mut transaction, generation).await;
    settle(transaction, decided).await
}

async fn notice_in(transaction: &mut PgConnection, generation: i64) -> Result<(), ArchiveError> {
    leased(transaction, generation).await?;
    let mut state = locked(transaction).await?;
    let seen = open_due(transaction, &mut state).await?;
    store(transaction, &state, seen, state.healthy_until).await
}

/// Opens an outage when the heartbeat expired, with the backlog now, or when refusals wait,
/// with the snapshot their first refusal took. Returns the refusals seen.
async fn open_due(
    transaction: &mut PgConnection,
    state: &mut State,
) -> Result<Refusals, ArchiveError> {
    if let Some(expired) = state.healthy_until.filter(|until| *until < state.now) {
        open(transaction, state, expired).await?;
    }
    let seen = refusals(transaction).await?;
    if let (Some(since), None) = (seen.refusals.first_at, state.outage) {
        state.outage = Some(Episode {
            since,
            buffered: seen.backlog,
            watermark: seen.watermark,
        });
    }
    Ok(seen.refusals)
}

/// Renews the heartbeat after the drain made progress. Opens an outage for refusals, and
/// closes the open one once the drain passed its watermark.
pub async fn beat(drain: &mut Drain, trail: &Trail, beat: Beat) -> Result<(), ArchiveError> {
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = beat_in(&mut transaction, trail, beat).await;
    settle(transaction, decided).await
}

async fn beat_in(
    transaction: &mut PgConnection,
    trail: &Trail,
    beat: Beat,
) -> Result<(), ArchiveError> {
    leased(transaction, beat.generation).await?;
    let mut state = locked(transaction).await?;
    let seen = open_due(transaction, &mut state).await?;
    let closed = match state.outage {
        Some(episode) if passed(transaction, episode.watermark).await? => {
            close(transaction, trail, &mut state, episode).await?
        }
        _ => None,
    };
    let pending = closed.unwrap_or(seen);
    let healthy_for = TimeDelta::from_std(beat.healthy_for).unwrap_or(TimeDelta::MAX);
    let until = state.now.checked_add_signed(healthy_for);
    store(transaction, &state, pending, until).await
}

/// Opens an outage that started at `since`, unless one is open.
async fn open(
    transaction: &mut PgConnection,
    state: &mut State,
    since: DateTime<Utc>,
) -> Result<(), ArchiveError> {
    if state.outage.is_some() {
        return Ok(());
    }
    let (buffered, watermark): (i64, i64) = sqlx::query_as(BACKLOG)
        .fetch_one(transaction)
        .await
        .map_err(failed)?;
    state.outage = Some(Episode {
        since,
        buffered,
        watermark,
    });
    Ok(())
}

/// Whether no outbox row up to `watermark` waits any more.
async fn passed(transaction: &mut PgConnection, watermark: i64) -> Result<bool, ArchiveError> {
    sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM messaging.audit_outbox WHERE id <= $1)")
        .bind(watermark)
        .fetch_one(transaction)
        .await
        .map_err(failed)
}

/// Takes every refusal and queues the record of `episode`, which ends now. The refusals
/// left to report are none. `None` when a producer holds a shard row, so the outage stays
/// open until a later heartbeat.
async fn close(
    transaction: &mut PgConnection,
    trail: &Trail,
    state: &mut State,
    episode: Episode,
) -> Result<Option<Refusals>, ArchiveError> {
    if !lock_shards(transaction).await? {
        return Ok(None);
    }
    let (refused, first_at): (i64, Option<DateTime<Utc>>) = sqlx::query_as(TAKE)
        .fetch_one(&mut *transaction)
        .await
        .map_err(failed)?;
    let taken = Refusals { refused, first_at };
    let started = taken
        .first_at
        .map_or(episode.since, |first| first.min(episode.since));
    let outage = SinkOutage {
        started_at: Timestamp(started),
        ended_at: Some(Timestamp(state.now)),
        buffered: u64::try_from(episode.buffered).unwrap_or(0),
        refused: u64::try_from(taken.refused).unwrap_or(0),
    };
    let record = trail.record(state.now, Payload::SinkOutage(outage));
    queue(transaction, &record).await?;
    state.outage = None;
    Ok(Some(Refusals::default()))
}

/// Takes every shard row, the lock producers take, so a refusal lands wholly before the
/// report or after it, with a fresh snapshot. A producer holds its row only for its chat
/// transaction, which may wait on other chat transactions. So push-audit waits briefly and
/// gives up first, rather than let a deadlock abort a chat change. `false` when it gave up.
async fn lock_shards(transaction: &mut PgConnection) -> Result<bool, ArchiveError> {
    let statements = [
        "SAVEPOINT shards",
        "SELECT set_config('lock_timeout', '200ms', true)",
    ];
    for statement in statements {
        sqlx::query(statement)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
    }
    let locked = sqlx::query("SELECT 1 FROM messaging.audit_capacity ORDER BY shard FOR UPDATE")
        .execute(&mut *transaction)
        .await;
    let ending = match &locked {
        Ok(_) => "RELEASE SAVEPOINT shards",
        Err(error) if lock_not_available(error) => "ROLLBACK TO SAVEPOINT shards",
        Err(_) => return locked.map(|_| true).map_err(failed),
    };
    sqlx::query(ending)
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    if locked.is_ok() {
        sqlx::query("SELECT set_config('lock_timeout', '0', true)")
            .execute(transaction)
            .await
            .map_err(failed)?;
    }
    Ok(locked.is_ok())
}

/// A lock that `lock_timeout` gave up on.
fn lock_not_available(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| code == "55P03")
}

/// The refusals not yet reported, as committed now, with their snapshot.
async fn refusals(transaction: &mut PgConnection) -> Result<Seen, ArchiveError> {
    let (refused, first_at, backlog, watermark): (i64, Option<DateTime<Utc>>, i64, i64) =
        sqlx::query_as(REFUSALS)
            .fetch_one(transaction)
            .await
            .map_err(failed)?;
    Ok(Seen {
        refusals: Refusals { refused, first_at },
        backlog,
        watermark,
    })
}

/// The state row, locked until the transaction ends, with the database's time.
async fn locked(transaction: &mut PgConnection) -> Result<State, ArchiveError> {
    sqlx::query("INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING")
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    let row = sqlx::query(
        "SELECT clock_timestamp() AS now, healthy_until, outage_since, outage_buffered, \
         outage_watermark FROM messaging.audit_sink_state FOR UPDATE",
    )
    .fetch_one(transaction)
    .await
    .map_err(failed)?;
    let read = || -> Result<State, sqlx::Error> {
        let since: Option<DateTime<Utc>> = row.try_get("outage_since")?;
        let buffered: Option<i64> = row.try_get("outage_buffered")?;
        let watermark: Option<i64> = row.try_get("outage_watermark")?;
        Ok(State {
            now: row.try_get("now")?,
            healthy_until: row.try_get("healthy_until")?,
            outage: since.map(|since| Episode {
                since,
                buffered: buffered.unwrap_or(0),
                watermark: watermark.unwrap_or(0),
            }),
        })
    };
    read().map_err(failed)
}

/// Writes the heartbeat `until`, the open outage, and the refusals left to report.
async fn store(
    transaction: &mut PgConnection,
    state: &State,
    pending: Refusals,
    until: Option<DateTime<Utc>>,
) -> Result<(), ArchiveError> {
    sqlx::query(
        "UPDATE messaging.audit_sink_state SET healthy_until = $1, refused = $2, \
         refused_since = $3, outage_since = $4, outage_buffered = $5, \
         outage_watermark = $6, updated_at = now()",
    )
    .bind(until)
    .bind(pending.refused)
    .bind(pending.first_at)
    .bind(state.outage.map(|episode| episode.since))
    .bind(state.outage.map(|episode| episode.buffered))
    .bind(state.outage.map(|episode| episode.watermark))
    .execute(transaction)
    .await
    .map_err(failed)?;
    Ok(())
}
