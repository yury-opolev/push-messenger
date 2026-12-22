//! What a ledger rebuild adds, decided from the archive's manifests, its commit markers and
//! the ledger's tail alone. Nothing here reads a store.
//!
//! The days go on from the ledger's latest day, or from its recorded chain start, or from the
//! archive's first day when the ledger has none. Each day takes the manifest that its commit
//! marker names. A day without a marker takes the one manifest that links to the day before,
//! and a day with two of them is ambiguous. A day that does not link, and a missing day, stop
//! the plan: the operator decides then. The first days may be missing when the archive was allowed
//! to delete them (`messaging.audit_expired_day`).

use std::collections::{BTreeMap, BTreeSet};

use push_audit::record::Day;
use push_audit::{Hash, Manifest};

use crate::archive::ledger::{ChainStart, FinalizedDay};
pub use crate::archive::marker::Committed;

/// A manifest found in the archive, as the drainer of `generation` wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub generation: i64,
    pub manifest: Manifest,
    pub hash: Hash,
}

impl Candidate {
    pub fn new(generation: i64, manifest: Manifest) -> Candidate {
        let hash = manifest.hash();
        Candidate {
            generation,
            manifest,
            hash,
        }
    }
}

/// What the ledger holds now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tail {
    pub chain_start: Option<ChainStart>,
    /// The latest finalized day and its manifest.
    pub latest: Option<(Day, Hash)>,
}

/// The rows to add: the chain start when the ledger has none, and the days after its tail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub start: Option<ChainStart>,
    pub days: Vec<FinalizedDay>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RebuildError {
    #[error("{day} has manifests of generations {generations:?} that link, and no commit marker")]
    Ambiguous { day: Day, generations: Vec<i64> },
    #[error("the manifest of {0} does not link to the day before")]
    BrokenLink(Day),
    #[error("{0} has no manifest, but a later day has")]
    Gap(Day),
    #[error("the commit marker of {0} names a manifest that the archive does not hold")]
    MarkerMismatch(Day),
}

/// Plans the rows to add for `shard`.
pub fn plan(
    candidates: &[Candidate],
    markers: &BTreeMap<Day, Committed>,
    tail: &Tail,
    shard: u32,
) -> Result<Plan, RebuildError> {
    plan_expired(candidates, markers, tail, shard, &BTreeSet::new())
}

/// Plans the rows to add for `shard`, where the archive may have deleted the first days that
/// are in `expired`.
pub fn plan_expired(
    candidates: &[Candidate],
    markers: &BTreeMap<Day, Committed>,
    tail: &Tail,
    shard: u32,
    expired: &BTreeSet<Day>,
) -> Result<Plan, RebuildError> {
    let mut by_day: BTreeMap<Day, Vec<&Candidate>> = BTreeMap::new();
    for candidate in candidates {
        by_day
            .entry(candidate.manifest.day)
            .or_default()
            .push(candidate);
    }
    let Some(last) = by_day.keys().next_back().copied() else {
        return Ok(Plan {
            start: None,
            days: Vec::new(),
        });
    };
    let (first, mut previous) = match (tail.latest, tail.chain_start) {
        (Some((day, hash)), _) => (day.next(), Some(hash)),
        (None, Some(start)) => (Some(start.day), Some(start.genesis)),
        (None, None) => (by_day.keys().next().copied(), None),
    };
    let mut plan = Plan {
        start: None,
        days: Vec::new(),
    };
    let mut next = first;
    while let Some(day) = next.filter(|day| *day <= last) {
        let Some(options) = by_day.get(&day) else {
            skippable(&plan, expired, day)?;
            (previous, next) = (None, day.next());
            continue;
        };
        let chosen = choose(day, options, markers.get(&day), previous)?;
        if starts_chain(previous, tail) {
            plan.start = Some(ChainStart {
                shard,
                day,
                genesis: chosen.manifest.previous,
            });
        }
        plan.days.push(FinalizedDay {
            shard,
            day,
            manifest: chosen.hash,
            generation: chosen.generation,
            parts: Vec::new(),
        });
        previous = Some(chosen.hash);
        next = day.next();
    }
    Ok(plan)
}

/// A missing day is no gap when it is one of the first days and the archive may have deleted it.
fn skippable(plan: &Plan, expired: &BTreeSet<Day>, day: Day) -> Result<(), RebuildError> {
    match plan.days.is_empty() && expired.contains(&day) {
        true => Ok(()),
        false => Err(RebuildError::Gap(day)),
    }
}

/// Whether the chosen day starts a chain that the ledger does not record yet.
fn starts_chain(previous: Option<Hash>, tail: &Tail) -> bool {
    previous.is_none() && tail.chain_start.is_none()
}

/// The manifest of `day` that counts: the marker's, or else the only one that links to
/// `previous` (any, for the first day of a chain that has no start yet).
fn choose<'found>(
    day: Day,
    options: &[&'found Candidate],
    marker: Option<&Committed>,
    previous: Option<Hash>,
) -> Result<&'found Candidate, RebuildError> {
    let links =
        |candidate: &Candidate| previous.is_none_or(|hash| candidate.manifest.previous == hash);
    if let Some(marker) = marker {
        let named = options
            .iter()
            .find(|candidate| {
                (candidate.hash, candidate.generation) == (marker.manifest, marker.generation)
            })
            .ok_or(RebuildError::MarkerMismatch(day))?;
        return if links(named) {
            Ok(named)
        } else {
            Err(RebuildError::BrokenLink(day))
        };
    }
    let linking: Vec<&&Candidate> = options
        .iter()
        .filter(|candidate| links(candidate))
        .collect();
    match linking.as_slice() {
        [] => Err(RebuildError::BrokenLink(day)),
        [only] => Ok(only),
        several => Err(RebuildError::Ambiguous {
            day,
            generations: several
                .iter()
                .map(|candidate| candidate.generation)
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests;
