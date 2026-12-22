//! Which days a load request brings into the hot store, and whether they fit.
//!
//! The plan is pure: the caller reads the facts, and nothing is inserted before the plan
//! passes the size cap. A day outside the keeper's window is loaded as a loan, which the keeper
//! drops when its time is over. A day inside the window is loaded as the keeper would load it,
//! and stays with the window. A loan that is held already is extended instead.

use push_audit::record::Day;
use serde::Serialize;

/// How many bytes a day takes in the hot store for each byte it takes in the archive. The
/// archive holds compressed text, and the hot store holds the text and its indexes.
pub const HOT_BYTES_PER_ARCHIVE_BYTE: u64 = 6;

/// How the hot store holds a day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    No,
    /// Whole, from the ledger's manifest, as a day of the keeper's window.
    Window,
    /// Whole, from the ledger's manifest, as a loan.
    Loan,
}

/// What is known of one requested day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayFact {
    pub day: Day,
    /// Whether the ledger records the day as finalized.
    pub finalized: bool,
    pub held: Held,
    /// Whether the day lies in the keeper's window.
    pub window: bool,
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

/// A day to load, and whether it is a loan that the keeper drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planned {
    pub day: Day,
    pub loan: bool,
}

/// The days to load, the loans to extend, and the days that are left as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadPlan {
    pub load: Vec<Planned>,
    pub extend: Vec<Day>,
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
/// against `cap_bytes` with the estimate of the loans to make. Days of the window are the
/// keeper's and do not count.
pub fn plan_load(
    facts: &[DayFact],
    loaned_bytes: u64,
    cap_bytes: u64,
) -> Result<LoadPlan, TooLarge> {
    let mut plan = LoadPlan {
        load: Vec::new(),
        extend: Vec::new(),
        skipped: Vec::new(),
    };
    let mut needed = loaned_bytes;
    for fact in facts {
        let skip = |reason| Skipped {
            day: fact.day,
            reason,
        };
        match (fact.finalized, fact.held) {
            (false, _) => plan.skipped.push(skip(SkipReason::NotFinalized)),
            (true, Held::Window) => plan.skipped.push(skip(SkipReason::AlreadyLoaded)),
            (true, Held::Loan) => plan.extend.push(fact.day),
            (true, Held::No) => {
                plan.load.push(Planned {
                    day: fact.day,
                    loan: !fact.window,
                });
                if !fact.window {
                    let estimate = fact
                        .archive_bytes
                        .saturating_mul(HOT_BYTES_PER_ARCHIVE_BYTE);
                    needed = needed.saturating_add(estimate);
                }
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
