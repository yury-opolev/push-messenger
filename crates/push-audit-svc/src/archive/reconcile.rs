//! Matching staging and the archive with the ledger at a restart.
//!
//! The ledger is the record of the chain. An archive that holds days the ledger does not know
//! is refused: the ledger is missing or behind. A staged day that the chain does not cover is
//! a late upload. It is stale when none of its parts was acknowledged, and refused when one
//! was, since its rows are gone from the outbox.

use push_audit::record::Day;
use push_audit::{Hash, Segment};

use super::finalize::official;
use super::ledger::{ChainStart, FinalizedDay, Ledger};
use super::recover::FoundDay;
use super::staging::{self, Walked};
use super::{ArchiveError, Stores, segment};
use crate::sink::TrailStore;

/// What the ledger knows about a shard.
pub(super) struct Known {
    pub(super) shard: u32,
    pub(super) start: Option<ChainStart>,
    /// The latest finalized day.
    pub(super) tip: Option<Day>,
    /// The genesis of the first open day.
    pub(super) genesis: Hash,
}

impl Known {
    /// Each staged day: settled, orphaned or open.
    pub(super) async fn days(
        &self,
        stores: &Stores,
        ledger: &mut dyn Ledger,
    ) -> Result<Vec<FoundDay>, ArchiveError> {
        let mut genesis = Some(self.genesis);
        let mut days = Vec::new();
        for day in staging::days(&stores.staging, self.shard).await? {
            let segment = segment(day, self.shard);
            let finalized = match self.tip {
                Some(tip) if day <= tip => ledger.finalized_day(self.shard, day).await?,
                _ => None,
            };
            let (closed, parts) = if let Some(recorded) = finalized {
                (true, settled(stores, &recorded).await?)
            } else if self.uncovered(day) {
                (true, orphaned(stores, ledger, segment).await?)
            } else {
                (false, open_day(stores, segment, genesis.take()).await?)
            };
            days.push(FoundDay { day, closed, parts });
        }
        Ok(days)
    }

    /// A day before the chain start, or a day up to the tip without a ledger record.
    fn uncovered(&self, day: Day) -> bool {
        self.start.is_none_or(|start| day < start.day) || self.tip.is_some_and(|tip| day <= tip)
    }
}

/// Refuses an archive that holds manifests or objects the ledger does not account for: any,
/// when no chain started, or of days before the chain start. A ledger without a start but
/// with finalized days is refused too.
pub(super) async fn archive_follows_ledger(
    locked: &TrailStore,
    shard: u32,
    start: Option<&ChainStart>,
    finalized: bool,
) -> Result<(), ArchiveError> {
    if start.is_none() && finalized {
        return Err(behind(shard, "finalized days without a chain start"));
    }
    for prefix in ["manifests", "days"] {
        for name in locked.list(&format!("{prefix}/{shard}")).await? {
            let day = name
                .split('/')
                .nth(2)
                .and_then(|day| day.parse::<Day>().ok());
            if start.is_none_or(|start| day.is_none_or(|day| day < start.day)) {
                return Err(behind(
                    shard,
                    &format!("{name}, which it does not account for"),
                ));
            }
        }
    }
    Ok(())
}

fn behind(shard: u32, found: &str) -> ArchiveError {
    ArchiveError::LedgerBehind(format!(
        "the ledger of shard {shard} is missing or behind the archive, which holds {found}; \
         restore the ledger together with the archive"
    ))
}

/// The parts of a day the chain does not cover: all stale, unless one was acknowledged.
async fn orphaned(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    segment: Segment,
) -> Result<Walked, ArchiveError> {
    let acked = ledger.acked_parts(segment.shard, segment.day).await?;
    let parts = staging::read(stores, segment).await?;
    if let Some(part) = parts.iter().find(|part| acked.contains(&part.name)) {
        return Err(ArchiveError::Unreconciled {
            day: segment.day,
            part: part.name.clone(),
        });
    }
    Ok(Walked {
        accepted: Vec::new(),
        stale: parts,
    })
}

/// The parts of an open day that continue its chain, each synced again, and the stale rest.
async fn open_day(
    stores: &Stores,
    segment: Segment,
    genesis: Option<Hash>,
) -> Result<Walked, ArchiveError> {
    let read = staging::read(stores, segment).await?;
    let walked = staging::walk(segment.day, read, genesis)?;
    for part in &walked.accepted {
        stores.staging.sync(&part.name).await?;
    }
    Ok(walked)
}

/// The parts of a finalized day: those its recorded manifest holds, and the stale rest. The
/// recorded day is verified and synced again first.
async fn settled(stores: &Stores, recorded: &FinalizedDay) -> Result<Walked, ArchiveError> {
    official(stores, recorded).await?;
    let mut walked = Walked::default();
    let segment = segment(recorded.day, recorded.shard);
    for part in staging::read(stores, segment).await? {
        if recorded.parts.contains(&part.name) {
            walked.accepted.push(part);
        } else {
            walked.stale.push(part);
        }
    }
    Ok(walked)
}
