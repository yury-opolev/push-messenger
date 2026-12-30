//! The sweep of a legal hold: it sets the hold on every version of the archive when
//! `retention.legalHold` is turned on, and clears it when it is turned off.
//!
//! Objects written while the hold is on are held as they are written
//! ([`TrailStore::holding_new`]). The sweep reaches the ones that were there before. Its
//! progress is the last day done, in `messaging.audit_hold_state`, so a sweep that stops goes
//! on from there. A sweep that reached the end is marked as finished and does not run again.
//!
//! push-audit clears only a hold that it set itself ([`HoldBook`]). Azure's hold has no owner, so
//! a person may have set one for a legal case. The sweep looks for such holds and writes them down,
//! and does not change them.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use push_audit::record::Day;
use sqlx::PgConnection;

use super::RetentionError;
use super::holds::{HoldBook, VersionKey};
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
/// A new sweep starts without old refusals.
const FORGET: &str = "UPDATE messaging.audit_version_hold SET refused_at = NULL";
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
        sqlx::query(FORGET).execute(&mut *self).await?;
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
    /// How many versions it held.
    pub versions: u64,
    /// How many versions it looked at.
    pub seen: u64,
    /// The last day it finished.
    pub through: Option<Day>,
    /// Whether it reached the end of the archive.
    pub complete: bool,
}

/// What clearing the holds of push-audit did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub versions: u64,
    pub refused: u64,
    /// The first refusal, for the log.
    pub why: Option<String>,
}

/// Goes over the versions of the archive that the last sweep did not reach, and records its
/// progress. With `held` it holds each version that is not held yet. Without, it changes nothing.
/// A held version that is not in the book was held by somebody else: it goes into the book as
/// such. It stops once it has looked at `limit` versions, at the end of a day, and a later call
/// goes on from there. After a finished sweep, and when no hold was ever set and none is wanted,
/// it does not ask the archive.
pub async fn sweep(
    book: &mut dyn HoldBook,
    archive: &TrailStore,
    held: bool,
    limit: u64,
) -> Result<Swept, RetentionError> {
    let nothing = Swept {
        complete: true,
        ..Swept::default()
    };
    let Some(done) = resume(book, held).await? else {
        return Ok(nothing);
    };
    let Some(holder) = archive.holder().filter(|_| archive.bucket().is_some()) else {
        return match held {
            true => Err(RetentionError::NoHolder),
            false => Ok(nothing),
        };
    };
    let mut swept = Swept::default();
    for (day, versions) in by_day(versions(archive).await?, done) {
        if swept.seen >= limit {
            return Ok(swept);
        }
        let known = book.on_day(day).await?;
        for version in versions {
            let key = (version.name, version.version);
            swept.versions +=
                u64::from(visit(book, holder.as_ref(), (&key, day), (held, &known)).await?);
            swept.seen += 1;
        }
        swept.through = Some(day);
        book.done(day).await?;
    }
    book.done(ALL_DAYS).await?;
    swept.complete = true;
    Ok(swept)
}

/// Looks at one version. Answers whether it was held now.
async fn visit(
    book: &mut dyn HoldBook,
    holder: &dyn LegalHold,
    (key, day): (&VersionKey, Day),
    (wanted, known): (bool, &BTreeSet<VersionKey>),
) -> Result<bool, RetentionError> {
    let is_known = known.contains(key);
    if !wanted && is_known {
        return Ok(false);
    }
    if holder.held(&key.0, &key.1).await? {
        if !is_known {
            book.note(key, day, false).await?;
        }
        return Ok(false);
    }
    if wanted {
        holder.set_hold(&key.0, &key.1, true).await?;
        book.note(key, day, true).await?;
    }
    Ok(wanted)
}

/// Clears the holds that push-audit set, at most `limit` of them. One that the archive refuses
/// stays in the book for the next pass, and the others go on.
pub async fn clear(
    book: &mut dyn HoldBook,
    archive: &TrailStore,
    limit: u64,
) -> Result<Cleared, RetentionError> {
    let mut cleared = Cleared::default();
    let Some(holder) = archive.holder() else {
        return Ok(cleared);
    };
    for key in book.known(true, limit).await? {
        match holder.set_hold(&key.0, &key.1, false).await {
            Ok(()) => {
                book.gone(&key).await?;
                cleared.versions += 1;
            }
            Err(refused @ SinkError::HoldRefused { .. }) => {
                book.refused(&key).await?;
                cleared.refused += 1;
                cleared.why.get_or_insert_with(|| refused.to_string());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(cleared)
}

/// Looks again at the holds that others set, at most `limit` of them, and forgets those that are
/// gone.
pub async fn recheck(
    book: &mut dyn HoldBook,
    archive: &TrailStore,
    limit: u64,
) -> Result<(), RetentionError> {
    let Some(holder) = archive.holder() else {
        return Ok(());
    };
    for key in book.known(false, limit).await? {
        match holder.held(&key.0, &key.1).await? {
            true => book.seen(&key).await?,
            false => book.gone(&key).await?,
        }
    }
    Ok(())
}

/// Every version of the archive's days, if it keeps versions.
pub(super) async fn versions(archive: &TrailStore) -> Result<Vec<ObjectVersion>, SinkError> {
    let mut listed = Vec::new();
    if let Some(bucket) = archive.bucket() {
        for folder in FOLDERS {
            listed.extend(bucket.versions(&format!("{folder}/")).await?);
        }
    }
    Ok(listed)
}

/// Where the sweep for the hold `held` goes on: after the last day swept, or from the start
/// when the sweep was for the other state. `None` when there is nothing to do: the sweep is
/// finished, or no hold was ever set and none is wanted.
async fn resume(
    progress: &mut dyn HoldBook,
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
pub(super) fn by_day(
    versions: Vec<ObjectVersion>,
    after: Option<Day>,
) -> BTreeMap<Day, Vec<ObjectVersion>> {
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
    days
}

/// The day an archive object belongs to, from `<folder>/<shard>/<day>[...]` or
/// `attachments/<day>/<id>`.
pub(super) fn day_of(name: &str) -> Option<Day> {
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
pub(crate) mod tests;
