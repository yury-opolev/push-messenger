//! Which store answers for each day of an export, decided from facts alone.
//!
//! A finalized day is read from the hot store when its marker names the manifest that the
//! ledger records, and from the archive otherwise. A day that is not finalized yet is open, or
//! a gap that the report names. Nothing here reads a store.

use std::collections::BTreeMap;

use push_audit::Hash;
use push_audit::record::Day;

/// The days an export covers, from the first to the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayRange {
    pub from: Day,
    pub to: Day,
}

impl DayRange {
    /// How many days the range holds. `None` when it runs backwards.
    pub fn day_count(&self) -> Option<u64> {
        let days = self.to.0.signed_duration_since(self.from.0).num_days();
        u64::try_from(days).ok().map(|days| days + 1)
    }

    pub fn days(self) -> impl Iterator<Item = Day> {
        let mut next = Some(self.from);
        std::iter::from_fn(move || {
            let day = next.filter(|day| *day <= self.to)?;
            next = day.next();
            Some(day)
        })
    }
}

/// What the ledger and the hot store say about the days of a range.
#[derive(Clone, Debug)]
pub struct DayFacts {
    /// The first day of the chain, if it started.
    pub chain_start: Option<Day>,
    /// The manifest hash that the ledger records for each finalized day.
    pub finalized: BTreeMap<Day, Hash>,
    /// The manifest hash that the hot store's marker names for each loaded day.
    pub hot_marked: BTreeMap<Day, Hash>,
    pub hot_enabled: bool,
    /// The day that is open now.
    pub today: Day,
}

/// Why a day gives no records, and is reported as a gap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GapReason {
    /// The day is before the chain started, so nothing was recorded.
    BeforeChain,
    /// The day is over but not finalized yet.
    NotFinalized,
    /// Neither the hot store nor the archive gave a day that verifies.
    Unverified { problems: String },
    /// The retention of the day is over, and its objects may be gone.
    Expired,
    /// An object of the day is in the archive tier. It was asked back, which takes hours.
    Rehydrating,
}

/// Where the records of a day come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The hot store, checked against this manifest.
    Hot {
        manifest: Hash,
    },
    /// The archive, read through the ledger's manifest.
    Archive {
        manifest: Hash,
    },
    /// The day is still open: what the hot store holds so far, best effort.
    OpenDay,
    Gap(GapReason),
}

/// The plan of one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayPlan {
    pub day: Day,
    pub source: Source,
    /// The hot store's marker names another manifest than the ledger records.
    pub hot_mismatch: bool,
}

/// One entry for each day of `range`, in order.
pub fn plan(range: DayRange, facts: &DayFacts) -> Vec<DayPlan> {
    range.days().map(|day| plan_day(day, facts)).collect()
}

fn plan_day(day: Day, facts: &DayFacts) -> DayPlan {
    let marked = facts
        .hot_marked
        .get(&day)
        .filter(|_| facts.hot_enabled)
        .copied();
    let (source, hot_mismatch) = match facts.finalized.get(&day).copied() {
        Some(manifest) if marked == Some(manifest) => (Source::Hot { manifest }, false),
        Some(manifest) => (Source::Archive { manifest }, marked.is_some()),
        None => (unfinalized(day, facts), false),
    };
    DayPlan {
        day,
        source,
        hot_mismatch,
    }
}

fn unfinalized(day: Day, facts: &DayFacts) -> Source {
    match facts.chain_start {
        Some(start) if day >= start => {
            if day >= facts.today {
                Source::OpenDay
            } else {
                Source::Gap(GapReason::NotFinalized)
            }
        }
        _ => Source::Gap(GapReason::BeforeChain),
    }
}

#[cfg(test)]
mod tests;
