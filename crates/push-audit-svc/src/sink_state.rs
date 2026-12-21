//! The sink writer's row in `messaging.audit_sink_state`: its heartbeat, the outages it
//! reports and the settings it last recorded (docs/audit-trail.md, "Heartbeat and outages").
//!
//! Each change runs in one transaction on the drainer's connection. It locks the lease row
//! and checks the generation first, then locks the state row. So only the current drainer
//! writes the heartbeat. Times come from the database clock, as message-svc reads them.
//!
//! An outage episode opens when the drainer finds its heartbeat expired, or finds refused
//! records. It notes the start, the counted records waiting before it drains any, and the
//! highest outbox id then: the watermark. The episode closes once no row up to the
//! watermark waits. In that transaction the drainer takes the refusals and queues one
//! `sink.outage` record.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use push_audit::Label;
use push_audit::record::trail::{ArchiveUnverified, ConfigApplied, SinkOutage};
use push_audit::record::{Payload, Timestamp};
use sqlx::{Connection, PgConnection, Row};

use crate::archive::ArchiveError;
use crate::drain::Drain;
use crate::ledger_pg::{failed, leased, settle};
use push_store::register_audit_config;

use crate::trail::{Trail, queue};

/// The counted records waiting, and the highest outbox id.
const BACKLOG: &str = "SELECT (SELECT coalesce(sum(pending), 0)::bigint \
    FROM messaging.audit_capacity), \
    (SELECT coalesce(max(id), 0) FROM messaging.audit_outbox)";

/// The refusals not yet reported, and the first of them.
const REFUSALS: &str = "SELECT coalesce(sum(refused), 0)::bigint, min(first_at) \
    FROM messaging.audit_refusal";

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

/// At the start of a session, before it drains anything: opens an outage when the last
/// heartbeat expired, with the records waiting then.
pub async fn notice(drain: &mut Drain, generation: i64) -> Result<(), ArchiveError> {
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = notice_in(&mut transaction, generation).await;
    settle(transaction, decided).await
}

async fn notice_in(transaction: &mut PgConnection, generation: i64) -> Result<(), ArchiveError> {
    leased(transaction, generation).await?;
    let mut state = locked(transaction).await?;
    if let Some(expired) = state.healthy_until.filter(|until| *until < state.now) {
        open(transaction, &mut state, expired).await?;
    }
    let seen = refusals(transaction, false).await?;
    store(transaction, &state, seen, state.healthy_until).await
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
    if let Some(expired) = state.healthy_until.filter(|until| *until < state.now) {
        open(transaction, &mut state, expired).await?;
    }
    let seen = refusals(transaction, false).await?;
    if let Some(first) = seen.first_at {
        open(transaction, &mut state, first).await?;
    }
    let pending = match state.outage {
        Some(episode) if passed(transaction, episode.watermark).await? => {
            close(transaction, trail, &mut state, episode).await?
        }
        _ => seen,
    };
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
/// left to report are none.
async fn close(
    transaction: &mut PgConnection,
    trail: &Trail,
    state: &mut State,
    episode: Episode,
) -> Result<Refusals, ArchiveError> {
    let taken = refusals(transaction, true).await?;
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
    sqlx::query("UPDATE messaging.audit_refusal SET refused = 0, first_at = NULL")
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    state.outage = None;
    Ok(Refusals::default())
}

/// The refusals not yet reported. `take` locks them until the transaction ends, so none
/// counted meanwhile is lost when they are reset.
async fn refusals(transaction: &mut PgConnection, take: bool) -> Result<Refusals, ArchiveError> {
    if take {
        sqlx::query("SELECT 1 FROM messaging.audit_refusal ORDER BY shard FOR UPDATE")
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
    }
    let (refused, first_at): (i64, Option<DateTime<Utc>>) = sqlx::query_as(REFUSALS)
        .fetch_one(transaction)
        .await
        .map_err(failed)?;
    Ok(Refusals { refused, first_at })
}

/// Queues an `archive.unverified` record when nothing proves the archive locked. Returns
/// whether it queued one.
pub async fn note_unverified(
    drain: &mut Drain,
    trail: &Trail,
    generation: i64,
) -> Result<bool, ArchiveError> {
    let Some(backend) = trail.unverified else {
        return Ok(false);
    };
    let label =
        |text: &str| Label::parse(text).map_err(|_| ArchiveError::Invalid(format!("label {text}")));
    let payload = Payload::ArchiveUnverified(ArchiveUnverified {
        backend: label(backend)?,
        reason: label("unlocked_override")?,
    });
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = async {
        leased(&mut transaction, generation).await?;
        let state = locked(&mut transaction).await?;
        queue(&mut transaction, &trail.record(state.now, payload)).await
    }
    .await;
    settle(transaction, decided).await?;
    Ok(true)
}

/// Makes the settings current and queues an `audit.config` record when they differ from the
/// current ones, as message-svc does when it starts. Returns whether it queued one.
pub async fn note_config(
    drain: &mut Drain,
    trail: &Trail,
    generation: i64,
    now: DateTime<Utc>,
) -> Result<bool, ArchiveError> {
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = note_config_in(&mut transaction, trail, generation, now).await;
    let noted = decided.as_ref().is_ok_and(|noted| *noted);
    settle(transaction, decided.map(drop)).await?;
    Ok(noted)
}

async fn note_config_in(
    transaction: &mut PgConnection,
    trail: &Trail,
    generation: i64,
    now: DateTime<Utc>,
) -> Result<bool, ArchiveError> {
    leased(transaction, generation).await?;
    let settings = trail.settings.to_string();
    let changed = register_audit_config(transaction, &trail.version, &settings)
        .await
        .map_err(failed)?;
    let Some(previous_version) = changed else {
        return Ok(false);
    };
    let payload = Payload::ConfigApplied(ConfigApplied {
        settings: trail.settings.clone(),
        previous_version,
    });
    queue(transaction, &trail.record(now, payload)).await?;
    Ok(true)
}

/// The state row, locked until the transaction ends, with the database's time.
async fn locked(transaction: &mut PgConnection) -> Result<State, ArchiveError> {
    sqlx::query("INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING")
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    let row = sqlx::query(
        "SELECT now() AS now, healthy_until, outage_since, outage_buffered, \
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
