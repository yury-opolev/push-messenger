//! The days whose archive objects the lifecycle rule of the archive may now delete.
//!
//! A day is marked once its lock is over (`lock_days` after its objects were written). An
//! object of a marked day that is missing is not tampering: an export reports the day as
//! expired, and a ledger rebuild goes on from the first day that is left.

use std::collections::BTreeSet;

use chrono::{Days, NaiveDate};
use push_audit::record::{Day, Timestamp};
use push_audit::retention::Policy;
use sqlx::PgConnection;

use super::RetentionError;
use crate::archive::ledger::Ledger;
use crate::drain::Drain;

const MARK: &str = "INSERT INTO messaging.audit_expired_day (shard, day, expired_at) \
    SELECT $1, expired::date, $4 FROM generate_series($2::date, $3::date, '1 day') AS expired \
    ON CONFLICT DO NOTHING";
const LATEST: &str = "SELECT max(day) FROM messaging.audit_expired_day WHERE shard = $1";
const LISTED: &str =
    "SELECT day FROM messaging.audit_expired_day WHERE shard = $1 AND day BETWEEN $2 AND $3";

/// The last day whose lock is over at `now`, or `None` while no lock has ended. A day is over
/// the day after it, and its objects stay locked for `lock_days` from then.
pub fn last_unlocked_day(policy: &Policy, now: Timestamp) -> Option<Day> {
    let unlocked = now.0.checked_sub_days(Days::new(policy.lock_days))?;
    Day(unlocked.date_naive()).previous()
}

/// Marks the days from the start of the chain to the last whose lock is over. Does nothing
/// under a legal hold. Returns how many days it marked.
pub async fn mark(
    drain: &mut Drain,
    shard: u32,
    policy: &Policy,
    now: Timestamp,
) -> Result<u64, RetentionError> {
    let Some(through) = last_unlocked_day(policy, now).filter(|_| !policy.legal_hold) else {
        return Ok(0);
    };
    let Some(start) = drain.chain_start(shard).await? else {
        return Ok(0);
    };
    let marked: Option<NaiveDate> = sqlx::query_scalar(LATEST)
        .bind(i32::try_from(shard).unwrap_or(i32::MAX))
        .fetch_one(&mut drain.connection)
        .await?;
    let from = marked
        .and_then(|day| day.succ_opt())
        .map_or(start.day.0, |next| next.max(start.day.0));
    if from > through.0 {
        return Ok(0);
    }
    let marked = sqlx::query(MARK)
        .bind(i32::try_from(shard).unwrap_or(i32::MAX))
        .bind(from)
        .bind(through.0)
        .bind(now.0)
        .execute(&mut drain.connection)
        .await?;
    Ok(marked.rows_affected())
}

/// The days of `from` to `to` that are marked.
pub async fn listed(
    connection: &mut PgConnection,
    shard: u32,
    from: Day,
    to: Day,
) -> Result<BTreeSet<Day>, sqlx::Error> {
    let days: Vec<NaiveDate> = sqlx::query_scalar(LISTED)
        .bind(i32::try_from(shard).unwrap_or(i32::MAX))
        .bind(from.0)
        .bind(to.0)
        .fetch_all(connection)
        .await?;
    Ok(days.into_iter().map(Day).collect())
}

/// The days of `from` to `to` that are marked, read on a connection of its own.
pub async fn listed_on(
    connector: &push_store::Connector,
    shard: u32,
    from: Day,
    to: Day,
) -> Result<BTreeSet<Day>, RetentionError> {
    let mut drain = Drain::connect(&connector.options()).await?;
    let days = listed(&mut drain.connection, shard, from, to).await;
    drain.close().await?;
    Ok(days?)
}

/// Every day that is marked.
pub async fn all(connection: &mut PgConnection, shard: u32) -> Result<BTreeSet<Day>, sqlx::Error> {
    let first = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap_or(NaiveDate::MIN);
    let last = NaiveDate::from_ymd_opt(9999, 12, 31).unwrap_or(NaiveDate::MAX);
    listed(connection, shard, Day(first), Day(last)).await
}
