//! A restart in two steps, so no outbox row is chained twice.
//!
//! [`Recovery::find`] only reads. It verifies finalized days that still have staged parts,
//! walks the open days, and collects the outbox rows of every part that counts. It syncs
//! each such part, or the archived day, again first: an earlier run may have made it visible
//! without a sync. The drain
//! deletes those rows before anything else. Only then does [`Recovery::resume`] finalize,
//! delete parts and roll. A crash at any point leaves each part in staging until its rows
//! are acknowledged, so the next start finds them again.

use std::collections::HashSet;

use push_audit::record::Day;
use push_audit::{ChainWriter, Hash, Manifest};

use super::finalize::{self, latest_manifest, manifest_name, read_verified};
use super::staging::{self, Walked};
use super::{Archive, ArchiveError, Stores, next, resume, segment};

/// What a restart found, before it changes anything.
pub struct Recovery {
    stores: Stores,
    shard: u32,
    generation: i64,
    latest: Option<Manifest>,
    days: Vec<FoundDay>,
}

struct FoundDay {
    day: Day,
    finalized: bool,
    parts: Walked,
}

impl Recovery {
    /// Reads the archive and staging of `shard` for drain `generation`, and changes nothing.
    pub async fn find(
        stores: Stores,
        shard: u32,
        generation: i64,
    ) -> Result<Recovery, ArchiveError> {
        let latest = latest_manifest(&stores.locked, shard).await?;
        let finalized = latest.as_ref().map(|manifest| manifest.day);
        let mut genesis = Some(latest.as_ref().map_or(Hash::ZERO, Manifest::hash));
        let mut days = Vec::new();
        for day in staging::days(&stores.staging, shard).await? {
            let finalized = finalized.is_some_and(|finalized| day <= finalized);
            let parts = if finalized {
                settled(&stores, segment(day, shard)).await?
            } else {
                let read = staging::read(&stores, segment(day, shard)).await?;
                let walked = staging::walk(day, read, genesis.take())?;
                for part in &walked.accepted {
                    stores.staging.sync(&part.name).await?;
                }
                walked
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

    /// The outbox rows of every part that counts. A crash may have left them in the outbox
    /// though they are chained. The drain deletes them before [`Recovery::resume`].
    pub fn chained(&self) -> Vec<i64> {
        let accepted = self.days.iter().flat_map(|day| &day.parts.accepted);
        accepted
            .flat_map(|part| part.outbox.iter().copied())
            .collect()
    }

    /// The stale parts found, by name.
    pub fn stale(&self) -> Vec<String> {
        let stale = self.days.iter().flat_map(|day| &day.parts.stale);
        stale.map(|part| part.name.clone()).collect()
    }

    /// Deletes the parts of finalized days, finalizes the open days that are over, resumes
    /// the chain of the last one, and rolls to `today`. Call it only once the rows of
    /// [`Recovery::chained`] are acknowledged.
    pub async fn resume(self, today: Day) -> Result<Archive, ArchiveError> {
        let genesis = self.latest.as_ref().map_or(Hash::ZERO, Manifest::hash);
        let start = self.latest.as_ref().map(|manifest| next(manifest.day));
        let first_open = self
            .days
            .iter()
            .find(|day| !day.finalized)
            .map(|day| day.day);
        let start = start.or(first_open).unwrap_or(today);
        let last_open = self
            .days
            .iter()
            .rev()
            .find(|day| !day.finalized)
            .map(|day| day.day);
        let mut archive = Archive {
            writer: ChainWriter::new(segment(start, self.shard), genesis),
            genesis,
            generation: self.generation,
            stores: self.stores,
            chained: Vec::new(),
        };
        for found in self.days {
            archive.catch_up(found, last_open).await?;
        }
        archive.roll(today).await?;
        Ok(archive)
    }
}

impl Archive {
    async fn catch_up(
        &mut self,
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
        let (genesis, generation) = (self.genesis, self.generation);
        self.genesis =
            finalize::finalize(&self.stores, segment, genesis, generation, &accepted).await?;
        self.writer =
            ChainWriter::new(super::segment(next(found.day), segment.shard), self.genesis);
        Ok(())
    }
}

/// The parts of a finalized day: those whose every record is in the verified archive, and
/// the stale rest.
async fn settled(stores: &Stores, segment: push_audit::Segment) -> Result<Walked, ArchiveError> {
    let day = read_verified(stores, segment)
        .await?
        .ok_or_else(|| ArchiveError::Missing(manifest_name(segment)))?;
    finalize::sync_day(&stores.locked, &day.manifest).await?;
    let archived: HashSet<&str> = day
        .objects
        .iter()
        .flat_map(|object| object.text.lines())
        .collect();
    let mut walked = Walked::default();
    for part in staging::read(stores, segment).await? {
        if part
            .lines
            .iter()
            .all(|line| archived.contains(line.as_str()))
        {
            walked.accepted.push(part);
        } else {
            walked.stale.push(part);
        }
    }
    Ok(walked)
}
