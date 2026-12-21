//! The sink writer's row in `messaging.audit_sink_state`: its heartbeat, the floor of the
//! outbox, the outages it reports and the settings it last recorded (docs/audit-trail.md).
//!
//! Each change runs in one transaction on the drainer's connection. It locks the lease row
//! and checks the generation first, then locks the state row. So only the current drainer
//! writes the heartbeat, and message-svc's count of refused records waits for the commit.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use push_audit::record::trail::{ConfigApplied, SinkOutage};
use push_audit::record::{Payload, Timestamp};
use sqlx::{Connection, PgConnection, Row};

use crate::archive::ArchiveError;
use crate::drain::Drain;
use crate::ledger_pg::{failed, leased, settle};
use crate::trail::{Trail, queue};

/// The lowest id that may still wait: the oldest row, or else the next id to be given.
const FLOOR: &str = "coalesce((SELECT min(id) FROM messaging.audit_outbox), \
    (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END \
     FROM messaging.audit_outbox_id_seq))";

/// One heartbeat of the drainer that holds `generation`.
#[derive(Clone, Copy, Debug)]
pub struct Beat {
    pub generation: i64,
    pub now: DateTime<Utc>,
    /// How long the heartbeat holds.
    pub healthy_for: Duration,
    /// The last cycle found fewer ready records than a batch.
    pub caught_up: bool,
}

/// The state row as the drainer reads it.
#[derive(Clone, Copy, Debug, Default)]
struct State {
    healthy_until: Option<DateTime<Utc>>,
    refused: i64,
    refused_since: Option<DateTime<Utc>>,
    outage_since: Option<DateTime<Utc>>,
    outage_buffered: Option<i64>,
}

impl State {
    /// Whether an outage waits for its record.
    fn in_outage(&self) -> bool {
        self.outage_since.is_some() || self.refused > 0
    }

    /// The record of the outage that ends at `now`. Refusals began when the outbox held
    /// `bound` records.
    fn outage(&self, bound: i64, now: DateTime<Utc>) -> SinkOutage {
        let started = [self.outage_since, self.refused_since]
            .into_iter()
            .flatten();
        let refused_from = if self.refused > 0 { bound } else { 0 };
        let buffered = self.outage_buffered.unwrap_or(0).max(refused_from);
        SinkOutage {
            started_at: Timestamp(started.min().unwrap_or(now)),
            ended_at: Some(Timestamp(now)),
            buffered: u64::try_from(buffered).unwrap_or(0),
            refused: u64::try_from(self.refused).unwrap_or(0),
        }
    }
}

/// Renews the heartbeat and the floor of the outbox. A heartbeat found stale starts an
/// outage, with the rows waiting then. Once the drain has caught up, an outage or refused
/// records are queued as one `sink.outage` record, and the count starts again.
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
    let stale = state.healthy_until.is_some_and(|until| until < beat.now);
    if stale && state.outage_since.is_none() {
        state.outage_since = state.healthy_until;
        state.outage_buffered = Some(waiting(transaction).await?);
    }
    if beat.caught_up && state.in_outage() {
        let payload = Payload::SinkOutage(state.outage(trail.bound, beat.now));
        queue(transaction, &trail.record(beat.now, payload)).await?;
        state = State::default();
    }
    let healthy_for = TimeDelta::from_std(beat.healthy_for).unwrap_or(TimeDelta::MAX);
    state.healthy_until = beat.now.checked_add_signed(healthy_for);
    store(transaction, &state).await
}

/// Queues an `audit.config` record when the settings differ from those last recorded, and
/// remembers them. Returns whether it queued one.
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
    locked(transaction).await?;
    let recorded: Option<String> =
        sqlx::query_scalar("SELECT config_version FROM messaging.audit_sink_state")
            .fetch_one(&mut *transaction)
            .await
            .map_err(failed)?;
    if recorded.as_deref() == Some(trail.version.as_str()) {
        return Ok(false);
    }
    let payload = Payload::ConfigApplied(ConfigApplied {
        settings: trail.settings.clone(),
        previous_version: recorded,
    });
    queue(transaction, &trail.record(now, payload)).await?;
    sqlx::query("UPDATE messaging.audit_sink_state SET config_version = $1")
        .bind(&trail.version)
        .execute(transaction)
        .await
        .map_err(failed)?;
    Ok(true)
}

/// The state row, locked until the transaction ends. Creates it when it is missing.
async fn locked(transaction: &mut PgConnection) -> Result<State, ArchiveError> {
    sqlx::query("INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING")
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    let row = sqlx::query(
        "SELECT healthy_until, refused, refused_since, outage_since, outage_buffered \
         FROM messaging.audit_sink_state FOR UPDATE",
    )
    .fetch_one(transaction)
    .await
    .map_err(failed)?;
    let read = || -> Result<State, sqlx::Error> {
        Ok(State {
            healthy_until: row.try_get("healthy_until")?,
            refused: row.try_get("refused")?,
            refused_since: row.try_get("refused_since")?,
            outage_since: row.try_get("outage_since")?,
            outage_buffered: row.try_get("outage_buffered")?,
        })
    };
    read().map_err(failed)
}

/// The rows waiting in the outbox.
async fn waiting(transaction: &mut PgConnection) -> Result<i64, ArchiveError> {
    sqlx::query_scalar("SELECT count(*) FROM messaging.audit_outbox")
        .fetch_one(transaction)
        .await
        .map_err(failed)
}

async fn store(transaction: &mut PgConnection, state: &State) -> Result<(), ArchiveError> {
    let update = format!(
        "UPDATE messaging.audit_sink_state SET healthy_until = $1, refused = $2, \
         refused_since = $3, outage_since = $4, outage_buffered = $5, \
         outbox_floor = {FLOOR}, updated_at = now()"
    );
    sqlx::query(&update)
        .bind(state.healthy_until)
        .bind(state.refused)
        .bind(state.refused_since)
        .bind(state.outage_since)
        .bind(state.outage_buffered)
        .execute(transaction)
        .await
        .map_err(failed)?;
    Ok(())
}
