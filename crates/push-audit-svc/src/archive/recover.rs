//! A restart in two steps, so no outbox row is chained twice.
//!
//! [`Recovery::find`] only reads. It reads the latest day that the ledger records as finalized,
//! verifies its manifest against the recorded hash and syncs it again, since its hash becomes
//! the next genesis. It settles finalized days that still have staged parts, walks the open
//! days, and syncs each part that counts. The drain then acknowledges those parts in the
//! ledger. Only then does [`Recovery::resume`] finalize, delete parts and roll. A crash at any
//! point leaves each part in staging until it is acknowledged, so the next start finds it.

use push_audit::record::Day;
use std::sync::Arc;

use push_audit::{ChainWriter, Hash};

use super::finalize::{self, Closing, official};
use super::ledger::{ChainStart, FinalizedDay, Ledger, PartAck};
use super::marker;
use super::reconcile::{Known, archive_follows_ledger};
use super::staging::{self, Walked};
use super::{Archive, ArchiveError, Stores, next, resume, segment};
use crate::forward::Forwarders;
use crate::hot::NoHot;

/// What a restart found, before it changes anything.
pub struct Recovery {
    stores: Stores,
    shard: u32,
    generation: i64,
    start: Option<ChainStart>,
    latest: Option<FinalizedDay>,
    days: Vec<FoundDay>,
}

pub(super) struct FoundDay {
    pub(super) day: Day,
    /// Settled or orphaned: its parts are deleted, never chained.
    pub(super) closed: bool,
    pub(super) parts: Walked,
}

impl Recovery {
    /// Reads the ledger, the archive and staging of `shard` for drain `generation`. It
    /// changes nothing but syncs again what it relies on. It refuses an archive that the
    /// ledger does not account for.
    pub async fn find(
        stores: Stores,
        ledger: &mut dyn Ledger,
        shard: u32,
        generation: i64,
    ) -> Result<Recovery, ArchiveError> {
        let start = ledger.chain_start(shard).await?;
        let latest = ledger.latest_day(shard).await?;
        archive_follows_ledger(&stores.locked, shard, start.as_ref(), latest.is_some()).await?;
        if let Some(recorded) = &latest {
            official(&stores, recorded).await?;
        }
        marker::reconcile(&stores.locked, ledger, shard, latest.as_ref()).await?;
        let known = Known {
            shard,
            start,
            tip: latest.as_ref().map(|day| day.day),
            genesis: genesis(start.as_ref(), latest.as_ref()),
        };
        let days = known.days(&stores, ledger).await?;
        Ok(Recovery {
            stores,
            shard,
            generation,
            start,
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
        let genesis = genesis(self.start.as_ref(), self.latest.as_ref());
        let mut open_days = self.days.iter().filter(|day| !day.closed);
        let start = self.latest.as_ref().map(|day| next(day.day));
        let start = start
            .or(self.start.map(|start| start.day))
            .or(open_days.clone().next().map(|day| day.day))
            .unwrap_or(today);
        let last_open = open_days.next_back().map(|day| day.day);
        if self.start.is_none() {
            let chain = ChainStart {
                shard: self.shard,
                day: start,
                genesis,
            };
            ledger.start_chain(chain, self.generation).await?;
        }
        let mut archive = Archive {
            writer: ChainWriter::new(segment(start, self.shard), genesis),
            genesis,
            generation: self.generation,
            stores: self.stores,
            chained: Vec::new(),
            hot: Arc::new(NoHot),
            forwarders: Forwarders::none(),
            sealer: None,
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
        if found.closed {
            staging::delete(&self.stores.staging, &accepted, false).await?;
            let stale = staging::names(&found.parts.stale);
            return staging::delete(&self.stores.staging, &stale, true).await;
        }
        if last_open == Some(found.day) {
            self.writer = resume(segment, self.genesis, &found.parts.accepted);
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

/// The genesis of the first open day: the latest recorded manifest, or the chain start.
fn genesis(start: Option<&ChainStart>, latest: Option<&FinalizedDay>) -> Hash {
    match (latest, start) {
        (Some(latest), _) => latest.manifest,
        (None, Some(start)) => start.genesis,
        (None, None) => Hash::ZERO,
    }
}
