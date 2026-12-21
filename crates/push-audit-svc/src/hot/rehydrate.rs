//! Which days a load request brings back into the hot store, and whether they fit.
//!
//! The plan is pure: the caller reads the facts, and nothing is inserted before the plan
//! passes the size cap. A loaded day is a loan: the keeper drops it when its time is over.

use push_audit::record::Day;
use serde::Serialize;

/// How many bytes a day takes in the hot store for each byte it takes in the archive. The
/// archive holds compressed text, and the hot store holds the text and its indexes.
pub const HOT_BYTES_PER_ARCHIVE_BYTE: u64 = 6;

/// What is known of one requested day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayFact {
    pub day: Day,
    /// Whether the ledger records the day as finalized.
    pub finalized: bool,
    /// Whether the hot store holds the day whole already, as a window day or as a loan.
    pub held: bool,
    /// What the day's objects take in the archive.
    pub archive_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    NotFinalized,
    AlreadyLoaded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub day: Day,
    pub reason: SkipReason,
}

/// The days to load, and the days that are left as they are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LoadPlan {
    pub load: Vec<Day>,
    pub skipped: Vec<Skipped>,
}

/// The request would take more hot store than the cap allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("loading the days needs about {needed} bytes, and at most {cap} are allowed")]
pub struct TooLarge {
    pub needed: u64,
    pub cap: u64,
}

/// Plans the load of `facts`. The bytes of the loans held already, `loaned_bytes`, count
/// against `cap_bytes` with the estimate of the days to load.
pub fn plan_load(
    facts: &[DayFact],
    loaned_bytes: u64,
    cap_bytes: u64,
) -> Result<LoadPlan, TooLarge> {
    let mut plan = LoadPlan {
        load: Vec::new(),
        skipped: Vec::new(),
    };
    let mut needed = loaned_bytes;
    for fact in facts {
        let skip = match (fact.finalized, fact.held) {
            (false, _) => Some(SkipReason::NotFinalized),
            (true, true) => Some(SkipReason::AlreadyLoaded),
            (true, false) => None,
        };
        match skip {
            Some(reason) => plan.skipped.push(Skipped {
                day: fact.day,
                reason,
            }),
            None => {
                plan.load.push(fact.day);
                needed = needed.saturating_add(
                    fact.archive_bytes
                        .saturating_mul(HOT_BYTES_PER_ARCHIVE_BYTE),
                );
            }
        }
    }
    if needed > cap_bytes {
        return Err(TooLarge {
            needed,
            cap: cap_bytes,
        });
    }
    Ok(plan)
}

#[cfg(test)]
mod tests;
