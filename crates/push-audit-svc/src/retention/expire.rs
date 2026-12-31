//! Expiring the records of accounts: their data keys are destroyed, and the hot rows of a
//! deleted account are deleted. The lines stay in the archive until its lock ends.

use std::collections::HashSet;

use push_audit::Label;
use push_audit::record::{Day, Timestamp};
use push_audit::retention::{Horizon, Policy, horizon};
use uuid::Uuid;

use super::RetentionError;
use super::held_months::HeldMonths;
use crate::erasure::{DataKeys, Month};
use crate::hot::HotMaintenance;

/// Why keys are destroyed at the end of retention.
pub const REASON: &str = "retention_expired";

/// What the expiry works on.
pub struct Targets<'a> {
    pub policy: &'a Policy,
    pub keys: Option<&'a dyn DataKeys>,
    pub hot: Option<&'a dyn HotMaintenance>,
}

/// What one pass destroyed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Expired {
    pub key_months: usize,
    pub hot_rows: u64,
    /// The hot store did not delete the rows of an account. The next pass tries again.
    pub hot_failed: bool,
}

impl Expired {
    fn add(&mut self, other: Expired) {
        self.key_months += other.key_months;
        self.hot_rows += other.hot_rows;
        self.hot_failed |= other.hot_failed;
    }
}

/// Expires the records of the deleted accounts, each by its own deletion time, and then of
/// every other account that holds keys, by the retention days. The keys of a month stay while
/// an object of it is under a legal hold, and all keys stay while the holds are not known.
pub async fn run(
    targets: &Targets<'_>,
    held: &mut HeldMonths<'_>,
    deleted: &[(Uuid, Timestamp)],
    now: Timestamp,
) -> Result<Expired, RetentionError> {
    let mut total = Expired::default();
    for (subject, at) in deleted {
        let found = horizon(Some(*at), targets.policy, now);
        total.add(account(targets, held, (*subject, found), true).await?);
    }
    let skip: HashSet<Uuid> = deleted.iter().map(|(subject, _)| *subject).collect();
    total.add(live(targets, held, &skip, now).await?);
    Ok(total)
}

async fn live(
    targets: &Targets<'_>,
    held: &mut HeldMonths<'_>,
    skip: &HashSet<Uuid>,
    now: Timestamp,
) -> Result<Expired, RetentionError> {
    let (Some(keys), Some(found)) = (targets.keys, horizon(None, targets.policy, now)) else {
        return Ok(Expired::default());
    };
    let Some(through) = through(found) else {
        return Ok(Expired::default());
    };
    let mut total = Expired::default();
    for subject in keys.subjects_through(through).await? {
        if !skip.contains(&subject) {
            total.add(account(targets, held, (subject, Some(found)), false).await?);
        }
    }
    Ok(total)
}

/// The last month whose keys are expired: a month that ended before the horizon, or the month
/// of a horizon that covers everything.
fn through(found: Horizon) -> Option<Month> {
    match found.all {
        true => Some(Month::of(found.day)),
        false => Month::ending_before(found.day),
    }
}

async fn account(
    targets: &Targets<'_>,
    held: &mut HeldMonths<'_>,
    (subject, found): (Uuid, Option<Horizon>),
    hot_rows: bool,
) -> Result<Expired, RetentionError> {
    let mut done = Expired::default();
    let Some(found) = found else {
        return Ok(done);
    };
    if let (Some(keys), Some(month)) = (targets.keys, through(found)) {
        let reason: Label = REASON.parse().map_err(|_| RetentionError::Reason)?;
        if let Some(keep) = held.known(&keys.months(subject, month).await?).await {
            done.key_months = keys.destroy(subject, month, &keep, &reason).await?.len();
        }
    }
    // Sealed lines need no deletion: their keys are gone, or a legal hold keeps them. A loaded day
    // without some of its lines would look changed.
    if let (true, Some(hot), None) = (hot_rows, targets.hot, targets.keys) {
        match hot.expire_subject(subject, after(found.day)).await {
            Ok(rows) => done.hot_rows = rows,
            Err(error) => {
                tracing::warn!(hot_behind = true, error = %error, "hot rows were not expired");
                done.hot_failed = true;
            }
        }
    }
    Ok(done)
}

/// The day after `day`, which bounds the rows to delete.
fn after(day: Day) -> Day {
    day.next().unwrap_or(day)
}

#[cfg(test)]
mod tests;
