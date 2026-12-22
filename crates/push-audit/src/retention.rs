//! When a record expires (docs/audit-trail.md, "Retention").
//!
//! A record of a live account expires `days` after its day. A record of a deleted account
//! expires `deletedAccountDays` after the deletion, but never later than the storage lock,
//! because the objects go then anyway. A legal hold suspends every expiry.

use chrono::{DateTime, Days, NaiveTime, Utc};

use crate::config::Retention;
use crate::record::{Day, Timestamp};

/// The retention settings that decide expiry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub days: u64,
    pub deleted_account_days: u64,
    /// The days the storage lock keeps each object: the longer of the two periods.
    pub lock_days: u64,
    pub legal_hold: bool,
}

impl Policy {
    /// The policy of the retention settings. A missing period counts as no expiry, which the
    /// settings check allows only for a trail that is off.
    pub fn new(retention: &Retention) -> Policy {
        let unbounded = i64::from(u32::MAX);
        let days = retention.days.unwrap_or(unbounded).max(0).unsigned_abs();
        let deleted = retention
            .deleted_account_days
            .unwrap_or(unbounded)
            .max(0)
            .unsigned_abs();
        Policy {
            days,
            deleted_account_days: deleted,
            lock_days: days.max(deleted),
            legal_hold: retention.legal_hold,
        }
    }
}

/// When the records of `day` expire, or `None` while a legal hold suspends expiry.
///
/// `deleted_at` is the time the account of the record's subject was deleted, if it was.
pub fn expires_at(day: Day, deleted_at: Option<Timestamp>, policy: &Policy) -> Option<Timestamp> {
    if policy.legal_hold {
        return None;
    }
    let live = after(start_of(day), policy.days);
    let expires = match deleted_at {
        None => live,
        Some(deleted) => {
            let after_deletion = after(deleted.0, policy.deleted_account_days);
            let lock = after(start_of(day), policy.lock_days);
            after_deletion.min(lock)
        }
    };
    Some(Timestamp(expires))
}

/// How far expiry has come: the records of the days up to `day` are expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Horizon {
    pub day: Day,
    /// Every record of the subject is expired, whatever its day. Only for a deleted account.
    pub all: bool,
}

/// The last day whose records of a subject have expired at `now`, or `None` while nothing
/// has, or while a legal hold suspends expiry. `deleted_at` is as for [`expires_at`].
pub fn horizon(deleted_at: Option<Timestamp>, policy: &Policy, now: Timestamp) -> Option<Horizon> {
    if policy.legal_hold {
        return None;
    }
    let before = |days: u64| {
        now.0
            .checked_sub_days(Days::new(days))
            .map(|at| at.date_naive())
    };
    let Some(deleted) = deleted_at else {
        return before(policy.days).map(|day| Horizon {
            day: Day(day),
            all: false,
        });
    };
    if after(deleted.0, policy.deleted_account_days) <= now.0 {
        return Some(Horizon {
            day: now.day(),
            all: true,
        });
    }
    before(policy.lock_days).map(|day| Horizon {
        day: Day(day),
        all: false,
    })
}

fn start_of(day: Day) -> DateTime<Utc> {
    day.0.and_time(NaiveTime::MIN).and_utc()
}

/// `moment` plus `days`, or the last moment there can be.
fn after(moment: DateTime<Utc>, days: u64) -> DateTime<Utc> {
    moment
        .checked_add_days(Days::new(days))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

#[cfg(test)]
mod tests;
