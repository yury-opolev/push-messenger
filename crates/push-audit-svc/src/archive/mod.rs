//! The archive: the chain of the open day in staging, and finalized days in the locked store.
//!
//! The drain appends each batch to the open day's chain and stages it as a sealed part. When
//! the day is over, [`Archive::roll`] finalizes it, and the hash of its manifest becomes the
//! genesis of the next day. A day without records gets a manifest too, so the days stay one
//! unbroken chain.

pub mod finalize;
pub mod format_jsonl;
pub mod sealed;
pub mod staging;

use std::sync::Arc;

use push_audit::record::{AuditRecord, Day, Timestamp};
use push_audit::{CanonicalError, ChainWriter, Hash, Manifest, Segment, decode_line};
use push_blob::keys::KeyWrapper;

use crate::sink::{SinkError, TrailStore};
use staging::StagedPart;

/// Why the archive cannot go on. The drain then stops and the outbox keeps the records.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Sink(#[from] SinkError),
    #[error("the trail key cannot wrap or unwrap a data key")]
    Key,
    #[error("an archive object is not valid: {0}")]
    Invalid(String),
    #[error("a record has no canonical form: {0}")]
    Canonical(#[from] CanonicalError),
    #[error("{0} differs from what was written")]
    Differs(String),
    #[error("{0} is missing")]
    Missing(String),
    #[error("the finalized day {day} does not verify: {problems}")]
    Unverified { day: Day, problems: String },
}

/// The locked archive, the staging area and the trail key.
#[derive(Clone)]
pub struct Stores {
    pub locked: TrailStore,
    pub staging: TrailStore,
    pub keys: Arc<dyn KeyWrapper>,
}

/// A record taken from the outbox, with its row id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub record: AuditRecord,
}

/// The chain of the open day.
pub struct Archive {
    stores: Stores,
    writer: ChainWriter,
    genesis: Hash,
}

/// An archive as a restart finds it.
pub struct Reopened {
    pub archive: Archive,
    /// The outbox rows of the last staged part. A crash may have left them in the outbox
    /// though they are chained, so the drain removes them before it reads.
    pub chained: Vec<i64>,
}

impl Archive {
    /// Picks up where the last run stopped: finalizes staged days that are over, resumes the
    /// chain of the last staged day, then rolls to `today`.
    pub async fn open(stores: Stores, shard: u32, today: Day) -> Result<Reopened, ArchiveError> {
        let latest = finalize::latest_manifest(&stores.locked, shard).await?;
        let staged = staging::days(&stores.staging, shard).await?;
        let last_parts = match staged.last() {
            Some(day) => staging::read(&stores, segment(*day, shard)).await?,
            None => Vec::new(),
        };
        let chained = last_parts.last().map(|part| part.outbox.clone());
        let finalized = latest.as_ref().map(|manifest| manifest.day);
        let genesis = latest.as_ref().map_or(Hash::ZERO, Manifest::hash);
        let start = finalized
            .and_then(Day::next)
            .or(staged.first().copied())
            .unwrap_or(today);
        let mut archive = Archive {
            writer: ChainWriter::new(segment(start, shard), genesis),
            genesis,
            stores,
        };
        for day in &staged {
            archive
                .catch_up(*day, finalized, &staged, &last_parts)
                .await?;
        }
        archive.roll(today).await?;
        Ok(Reopened {
            archive,
            chained: chained.unwrap_or_default(),
        })
    }

    /// One staged day found at start: settled again when finalized before, resumed when it is
    /// the last, finalized otherwise.
    async fn catch_up(
        &mut self,
        day: Day,
        finalized: Option<Day>,
        staged: &[Day],
        last_parts: &[StagedPart],
    ) -> Result<(), ArchiveError> {
        let shard = self.writer.segment().shard;
        if finalized.is_some_and(|finalized| day <= finalized) {
            return self.settle(segment(day, shard)).await;
        }
        if staged.last() == Some(&day) {
            self.writer = resume(segment(day, shard), self.genesis, last_parts)?;
            return Ok(());
        }
        self.genesis = finalize::finalize(&self.stores, segment(day, shard), self.genesis).await?;
        self.writer = ChainWriter::new(segment(next(day), shard), self.genesis);
        Ok(())
    }

    /// Finalizes again a day whose manifest exists, so its staging is verified and deleted.
    async fn settle(&self, segment: Segment) -> Result<(), ArchiveError> {
        let name = finalize::manifest_name(segment);
        let manifest = finalize::read_manifest(&self.stores.locked, &name)
            .await?
            .ok_or(ArchiveError::Missing(name))?;
        finalize::finalize(&self.stores, segment, manifest.previous).await?;
        Ok(())
    }

    /// Finalizes every day before `today`, empty days too, and opens the chain of `today`.
    pub async fn roll(&mut self, today: Day) -> Result<(), ArchiveError> {
        while self.writer.segment().day < today {
            let finished = self.writer.segment();
            self.genesis = finalize::finalize(&self.stores, finished, self.genesis).await?;
            self.writer =
                ChainWriter::new(segment(next(finished.day), finished.shard), self.genesis);
        }
        Ok(())
    }

    /// Chains a batch at `now` and stages it. On failure nothing is chained.
    pub async fn append(&mut self, batch: Vec<Queued>, now: Timestamp) -> Result<(), ArchiveError> {
        let mut writer = self.writer.clone();
        let mut lines = Vec::with_capacity(batch.len());
        let mut outbox = Vec::with_capacity(batch.len());
        for queued in batch {
            outbox.push(queued.id);
            lines.push(writer.append(queued.record, now)?);
        }
        staging::write(&self.stores, writer.segment(), &lines, outbox).await?;
        self.writer = writer;
        Ok(())
    }

    /// The day the chain is open for.
    pub fn day(&self) -> Day {
        self.writer.segment().day
    }
}

fn segment(day: Day, shard: u32) -> Segment {
    Segment { day, shard }
}

/// The day after `day`. The last day there can be has no next one and stays open.
fn next(day: Day) -> Day {
    day.next().unwrap_or(day)
}

fn resume(
    segment: Segment,
    genesis: Hash,
    parts: &[StagedPart],
) -> Result<ChainWriter, ArchiveError> {
    let first = parts.first().and_then(|part| part.lines.first());
    let last = parts.last().and_then(|part| part.lines.last());
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(ChainWriter::new(segment, genesis));
    };
    let read =
        |line: &str| decode_line(line).map_err(|error| ArchiveError::Invalid(error.to_string()));
    Ok(ChainWriter::resume(
        segment,
        genesis,
        &read(first)?,
        &read(last)?,
    ))
}
