//! The trail's own notes about push-audit: that nothing proves its archive locked, and the
//! settings it runs with. Each is queued under the lease, in the transaction that decides it.

use chrono::{DateTime, Utc};
use push_audit::Label;
use push_audit::record::Payload;
use push_audit::record::trail::{ArchiveUnverified, ConfigApplied};
use push_store::register_audit_config;
use sqlx::{Connection, PgConnection};

use crate::archive::ArchiveError;
use crate::drain::Drain;
use crate::ledger_pg::{failed, leased, settle};
use crate::trail::{Trail, Unverified, queue};

/// Queues an `archive.unverified` record when nothing proves the archive locked, once for
/// each start of push-audit, tracked in the state row: a session that fails and starts
/// again records nothing more.
/// Returns whether it queued one.
pub async fn note_unverified(
    drain: &mut Drain,
    trail: &Trail,
    generation: i64,
) -> Result<bool, ArchiveError> {
    let Some(unverified) = trail.unverified else {
        return Ok(false);
    };
    let mut transaction = drain.connection.begin().await.map_err(failed)?;
    let decided = note_unverified_in(&mut transaction, trail, unverified, generation).await;
    let noted = decided.as_ref().is_ok_and(|noted| *noted);
    settle(transaction, decided.map(drop)).await?;
    Ok(noted)
}

async fn note_unverified_in(
    transaction: &mut PgConnection,
    trail: &Trail,
    unverified: Unverified,
    generation: i64,
) -> Result<bool, ArchiveError> {
    leased(transaction, generation).await?;
    sqlx::query("INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING")
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    let (recorded, now): (Option<uuid::Uuid>, DateTime<Utc>) = sqlx::query_as(
        "SELECT unverified_run, clock_timestamp() FROM messaging.audit_sink_state FOR UPDATE",
    )
    .fetch_one(&mut *transaction)
    .await
    .map_err(failed)?;
    if recorded == Some(unverified.run) {
        return Ok(false);
    }
    let label =
        |text: &str| Label::parse(text).map_err(|_| ArchiveError::Invalid(format!("label {text}")));
    let payload = Payload::ArchiveUnverified(ArchiveUnverified {
        backend: label(unverified.backend)?,
        reason: label("unlocked_override")?,
    });
    queue(transaction, &trail.record(now, payload)).await?;
    sqlx::query("UPDATE messaging.audit_sink_state SET unverified_run = $1")
        .bind(unverified.run)
        .execute(transaction)
        .await
        .map_err(failed)?;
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
