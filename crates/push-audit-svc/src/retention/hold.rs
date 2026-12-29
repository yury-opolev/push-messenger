//! The sweep of a legal hold: it sets the hold on every version of the archive when
//! `retention.legalHold` is turned on, and clears it when it is turned off.
//!
//! Objects written while the hold is on are held as they are written
//! ([`TrailStore::holding_new`]). The sweep reaches the ones that were there before. Its
//! progress is the last day done, in `messaging.audit_hold_state`, so a sweep that stops goes
//! on from there. A sweep that reached the end is marked as finished and does not run again.
//!
//! To clear, the sweep reads the hold of each version and clears only one that is held. The state
//! cannot say that a hold was ever on: an earlier version of push-audit left one for a hold that
//! never was. Reading needs no right that push-audit does not have, and clearing does.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use push_audit::record::Day;
use sqlx::PgConnection;

use super::RetentionError;
use crate::sink::bucket::ObjectVersion;
use crate::sink::{LegalHold, SinkError, TrailStore};

/// The folders of the archive that hold days. All but `attachments` are named
/// `<folder>/<shard>/<day>...`; a copy of attachment bytes is `attachments/<day>/<id>`.
const FOLDERS: [&str; 4] = ["days", "manifests", "committed", "attachments"];

/// The mark of a finished sweep, in place of its last day: later than every day of an archive.
const ALL_DAYS: Day = Day(NaiveDate::from_ymd_opt(9999, 12, 31).unwrap());

const STATE: &str = "SELECT held, swept_through FROM messaging.audit_hold_state";
const START: &str = "INSERT INTO messaging.audit_hold_state (held, swept_through, updated_at) \
    VALUES ($1, NULL, now()) \
    ON CONFLICT (singleton) DO UPDATE \
    SET held = EXCLUDED.held, swept_through = NULL, updated_at = now()";
const PROGRESS: &str = "UPDATE messaging.audit_hold_state \
    SET swept_through = $1, updated_at = now()";

/// Where the sweep of the hold stands: whether the hold is wanted and the last day swept.
#[async_trait::async_trait]
pub trait HoldProgress: Send {
    /// The state the last sweep worked for, and the last day it finished.
    async fn state(&mut self) -> Result<Option<(bool, Option<Day>)>, sqlx::Error>;

    /// Starts a sweep for `held` from the first day.
    async fn start(&mut self, held: bool) -> Result<(), sqlx::Error>;

    /// Records that `day` is done, or with [`ALL_DAYS`] that the sweep is finished.
    async fn done(&mut self, day: Day) -> Result<(), sqlx::Error>;
}

#[async_trait::async_trait]
impl HoldProgress for PgConnection {
    async fn state(&mut self) -> Result<Option<(bool, Option<Day>)>, sqlx::Error> {
        let state: Option<(bool, Option<NaiveDate>)> =
            sqlx::query_as(STATE).fetch_optional(&mut *self).await?;
        Ok(state.map(|(held, through)| (held, through.map(Day))))
    }

    async fn start(&mut self, held: bool) -> Result<(), sqlx::Error> {
        sqlx::query(START).bind(held).execute(&mut *self).await?;
        Ok(())
    }

    async fn done(&mut self, day: Day) -> Result<(), sqlx::Error> {
        sqlx::query(PROGRESS)
            .bind(day.0)
            .execute(&mut *self)
            .await?;
        Ok(())
    }
}

/// What a sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// How many versions it held or released.
    pub versions: u64,
    /// How many versions it looked at.
    pub seen: u64,
    /// The last day it finished.
    pub through: Option<Day>,
    /// Whether it reached the end of the archive.
    pub complete: bool,
}

/// Sets (`held`) or clears the hold on the versions of the archive that the last sweep did not
/// reach, and records its progress. It stops once it has looked at `limit` versions, at the end
/// of a day, and a later call goes on from there. After a finished sweep, and when no hold was
/// ever set and none is wanted, it does not ask the archive.
pub async fn sweep(
    progress: &mut dyn HoldProgress,
    archive: &TrailStore,
    held: bool,
    limit: u64,
) -> Result<Swept, RetentionError> {
    let Some(done) = resume(progress, held).await? else {
        return Ok(Swept {
            complete: true,
            ..Swept::default()
        });
    };
    let (Some(holder), Some(bucket)) = (archive.holder(), archive.bucket()) else {
        return match held {
            true => Err(RetentionError::NoHolder),
            false => Ok(Swept {
                complete: true,
                ..Swept::default()
            }),
        };
    };
    let mut listed = Vec::new();
    for folder in FOLDERS {
        listed.extend(bucket.versions(&format!("{folder}/")).await?);
    }
    let mut swept = Swept::default();
    for (day, versions) in by_day(listed, done) {
        if swept.seen >= limit {
            return Ok(swept);
        }
        for version in &versions {
            swept.versions += u64::from(change(holder.as_ref(), version, held).await?);
            swept.seen += 1;
        }
        swept.through = Some(day);
        progress.done(day).await?;
    }
    progress.done(ALL_DAYS).await?;
    swept.complete = true;
    Ok(swept)
}

/// Holds one version, or releases it if it is held. Answers whether it asked for a change.
async fn change(
    holder: &dyn LegalHold,
    version: &ObjectVersion,
    held: bool,
) -> Result<bool, SinkError> {
    let (name, id) = (&version.name, &version.version);
    if !held && !holder.held(name, id).await? {
        return Ok(false);
    }
    holder.set_hold(name, id, held).await?;
    Ok(true)
}

/// Where the sweep for the hold `held` goes on: after the last day swept, or from the start
/// when the sweep was for the other state. `None` when there is nothing to do: the sweep is
/// finished, or no hold was ever set and none is wanted.
async fn resume(
    progress: &mut dyn HoldProgress,
    held: bool,
) -> Result<Option<Option<Day>>, sqlx::Error> {
    match progress.state().await? {
        None if !held => Ok(None),
        Some((was, through)) if was == held => Ok((through != Some(ALL_DAYS)).then_some(through)),
        _ => {
            progress.start(held).await?;
            Ok(Some(None))
        }
    }
}

/// The versions of the days after `after`, oldest day first. A delete marker has no version
/// to hold, and an object that belongs to no day is left out.
fn by_day(versions: Vec<ObjectVersion>, after: Option<Day>) -> Vec<(Day, Vec<ObjectVersion>)> {
    let mut days: BTreeMap<Day, Vec<ObjectVersion>> = BTreeMap::new();
    for version in versions
        .into_iter()
        .filter(|version| !version.delete_marker)
    {
        let day = day_of(&version.name).filter(|day| after.is_none_or(|after| *day > after));
        if let Some(day) = day {
            days.entry(day).or_default().push(version);
        }
    }
    days.into_iter().collect()
}

/// The day an archive object belongs to, from `<folder>/<shard>/<day>[...]` or
/// `attachments/<day>/<id>`.
fn day_of(name: &str) -> Option<Day> {
    let mut parts = name.split('/');
    let index = if parts.next() == Some("attachments") {
        0
    } else {
        1
    };
    let part = parts.nth(index)?;
    part.trim_end_matches(".json").parse().ok()
}

#[cfg(test)]
mod tests;
