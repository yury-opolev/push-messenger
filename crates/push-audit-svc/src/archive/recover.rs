//! A restart in two steps, so no outbox row is chained twice.
//!
//! [`Recovery::find`] only reads. It reads the latest day that the ledger records as finalized,
//! verifies its manifest against the recorded hash and syncs it again, since its hash becomes
//! the next genesis. It settles finalized days that still have staged parts, walks the open
//! days, and syncs each part that counts. The drain then acknowledges those parts in the
//! ledger. Only then does [`Recovery::resume`] finalize, delete parts and roll. A crash at any
//! point leaves each part in staging until it is acknowledged, so the next start finds it.

use push_audit::record::Day;
use push_audit::{ChainWriter, Hash, Segment};

use super::finalize::{self, Closing, official};
use super::ledger::{FinalizedDay, Ledger, PartAck};
use super::staging::{self, Walked};
use super::{Archive, ArchiveError, Stores, next, resume, segment};

/// What a restart found, before it changes anything.
pub struct Recovery {
    stores: Stores,
    shard: u32,
    generation: i64,
    latest: Option<FinalizedDay>,
    days: Vec<FoundDay>,
}

struct FoundDay {
    day: Day,
    finalized: bool,
    parts: Walked,
}

impl Recovery {
    /// Reads the ledger, the archive and staging of `shard` for drain `generation`. It
    /// changes nothing but syncs again what it relies on.
    pub async fn find(
        stores: Stores,
        ledger: &mut dyn Ledger,
        shard: u32,
        generation: i64,
    ) -> Result<Recovery, ArchiveError> {
        let latest = ledger.latest_day(shard).await?;
        if let Some(recorded) = &latest {
            official(&stores, recorded).await?;
        }
        let mut genesis = Some(latest.as_ref().map_or(Hash::ZERO, |day| day.manifest));
        let mut days = Vec::new();
        for day in staging::days(&stores.staging, shard).await? {
            let finalized = latest.as_ref().is_some_and(|latest| day <= latest.day);
            let parts = if finalized {
                let recorded = ledger.finalized_day(shard, day).await?;
                let recorded = recorded.ok_or_else(|| missing(segment(day, shard)))?;
                settled(&stores, &recorded).await?
            } else {
                open_day(&stores, segment(day, shard), genesis.take()).await?
            };
            days.push(FoundDay {
                day,
                finalized,
                parts,
            });
        }
        Ok(Recovery {
            stores,
            shard,
            generation,
            latest,
            days,
        })
    }

    /// The parts that count, to acknowledge before [`Recovery::resume`]. A crash may have
    /// left their rows in the outbox though they are chained.
    pub fn chained(&self) -> Vec<PartAck> {
        let mut acks = Vec::new();
        for found in &self.days {
            acks.extend(found.parts.accepted.iter().map(|part| PartAck {
                shard: self.shard,
                day: found.day,
                name: part.name.clone(),
                outbox: part.outbox.clone(),
            }));
        }
        acks
    }

    /// The stale parts found, by name.
    pub fn stale(&self) -> Vec<String> {
        let stale = self.days.iter().flat_map(|day| &day.parts.stale);
        stale.map(|part| part.name.clone()).collect()
    }

    /// Deletes the parts of finalized days, finalizes the open days that are over, resumes
    /// the chain of the last one, and rolls to `today`. Call it only once the parts of
    /// [`Recovery::chained`] are acknowledged.
    pub async fn resume(
        self,
        ledger: &mut dyn Ledger,
        today: Day,
    ) -> Result<Archive, ArchiveError> {
        let genesis = self.latest.as_ref().map_or(Hash::ZERO, |day| day.manifest);
        let start = self.latest.as_ref().map(|day| next(day.day));
        let mut open_days = self.days.iter().filter(|day| !day.finalized);
        let start = start
            .or(open_days.clone().next().map(|day| day.day))
            .unwrap_or(today);
        let last_open = open_days.next_back().map(|day| day.day);
        let mut archive = Archive {
            writer: ChainWriter::new(segment(start, self.shard), genesis),
            genesis,
            generation: self.generation,
            stores: self.stores,
            chained: Vec::new(),
        };
        for found in self.days {
            archive.catch_up(ledger, found, last_open).await?;
        }
        archive.roll(ledger, today).await?;
        Ok(archive)
    }
}

impl Archive {
    async fn catch_up(
        &mut self,
        ledger: &mut dyn Ledger,
        found: FoundDay,
        last_open: Option<Day>,
    ) -> Result<(), ArchiveError> {
        let segment = segment(found.day, self.writer.segment().shard);
        let accepted = staging::names(&found.parts.accepted);
        if found.finalized {
            staging::delete(&self.stores.staging, &accepted, false).await?;
            let stale = staging::names(&found.parts.stale);
            return staging::delete(&self.stores.staging, &stale, true).await;
        }
        if last_open == Some(found.day) {
            self.writer = resume(segment, self.genesis, &found.parts.accepted)?;
            self.chained = accepted;
            return Ok(());
        }
        let closing = Closing {
            segment,
            genesis: self.genesis,
            generation: self.generation,
            chained: &accepted,
        };
        self.genesis = finalize::finalize(&self.stores, ledger, closing).await?;
        self.writer =
            ChainWriter::new(super::segment(next(found.day), segment.shard), self.genesis);
        Ok(())
    }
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

fn missing(segment: Segment) -> ArchiveError {
    ArchiveError::Missing(format!(
        "the ledger's record of {} of shard {}",
        segment.day, segment.shard
    ))
}
