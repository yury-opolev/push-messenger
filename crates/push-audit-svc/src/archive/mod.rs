//! The archive: the chain of the open day in staging, and finalized days in the locked store.
//!
//! The drain appends each batch to the open day's chain and stages it as a sealed part. When
//! the day is over, [`Archive::roll`] finalizes it, and the hash of its manifest becomes the
//! genesis of the next day. A day without records gets a manifest too, so the days stay one
//! unbroken chain. A restart goes through [`recover::Recovery`].

pub mod family_size;
pub mod finalize;
pub mod format_jsonl;
pub mod ledger;
pub mod marker;
pub mod objects;
pub mod read_ledger;
mod reconcile;
pub mod recover;
pub mod sealed;
pub mod staging;

use std::sync::Arc;

use push_audit::record::{AuditRecord, Day, Timestamp};
use push_audit::{CanonicalError, ChainEnd, ChainWriter, ChainedLine, Hash, Segment};
use push_blob::keys::KeyWrapper;

use crate::erasure::{KeyError, Sealer};
use crate::forward::Forwarders;
use crate::hot::{HotError, HotLine, HotWriter};
use crate::sink::{SinkError, TrailStore};
use finalize::Closing;
use ledger::{Ledger, PartAck};
use staging::StagedPart;

/// Why the archive cannot go on. The drain then stops and the outbox keeps the records.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Sink(#[from] SinkError),
    #[error("the trail key cannot wrap or unwrap a data key")]
    Key,
    #[error("a data key cannot be had: {0}")]
    DataKey(#[from] KeyError),
    #[error("an archive object is not valid: {0}")]
    Invalid(String),
    #[error("a record has no canonical form: {0}")]
    Canonical(#[from] CanonicalError),
    #[error("{0} differs from what was written")]
    Differs(String),
    #[error("{0} is missing")]
    Missing(String),
    #[error("{0} is archived and was asked back; it is read when it is online")]
    Rehydrating(String),
    #[error("the finalized day {day} does not verify: {problems}")]
    Unverified { day: Day, problems: String },
    #[error("the clock reads {now}, before the open day {open}; waiting for it")]
    ClockBehind { now: Day, open: Day },
    #[error("drain generation {held} was replaced by {current}; this drainer stops")]
    Fenced { held: i64, current: i64 },
    #[error("the ledger refused: {0}")]
    Refused(String),
    #[error("the ledger failed: {0}")]
    Ledger(String),
    #[error("{0}")]
    LedgerBehind(String),
    #[error(
        "part {part} of {day} was acknowledged, but {reason}; its rows are no longer in the \
         outbox, so it needs an operator"
    )]
    Unreconciled {
        day: Day,
        part: String,
        reason: &'static str,
    },
}

/// The locked archive, the staging area and the trail key.
#[derive(Clone)]
pub struct Stores {
    pub locked: TrailStore,
    pub staging: TrailStore,
    pub keys: Arc<dyn KeyWrapper>,
}

impl Stores {
    /// The stores for one attempt to finalize or verify a day: the archive pins the versions
    /// that this attempt writes and reads, and forgets them when the attempt ends.
    pub fn attempt(&self) -> Stores {
        Stores {
            locked: self.locked.attempt(),
            ..self.clone()
        }
    }
}

/// A record taken from the outbox, with its row id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub record: AuditRecord,
}

/// The chain of the open day, written by one drain generation.
pub struct Archive {
    stores: Stores,
    writer: ChainWriter,
    genesis: Hash,
    generation: i64,
    /// The parts of the open day's chain, as this drainer recovered or wrote them.
    chained: Vec<String>,
    /// Where each chained line also goes. It is a copy: the staged part is the record.
    hot: Arc<dyn HotWriter>,
    /// Where each staged line also goes, for a SIEM. Offering never waits.
    forwarders: Forwarders,
    /// Seals the payloads of records before they are chained, with `erasure: cryptoShred`.
    sealer: Option<Sealer>,
}

impl Archive {
    /// The archive that also feeds the hot store with each batch it chains.
    pub fn with_hot(self, hot: Arc<dyn HotWriter>) -> Archive {
        Archive { hot, ..self }
    }

    /// The archive that also offers each staged batch to the forwarding sinks.
    pub fn with_forwarders(self, forwarders: Forwarders) -> Archive {
        Archive { forwarders, ..self }
    }

    /// The archive that seals the payload of each record before it chains it.
    pub fn with_sealer(self, sealer: Sealer) -> Archive {
        Archive {
            sealer: Some(sealer),
            ..self
        }
    }

    /// The record as it is chained: sealed, when a sealer is set and the record calls for it.
    async fn sealed(&self, record: AuditRecord) -> Result<AuditRecord, ArchiveError> {
        match &self.sealer {
            Some(sealer) => sealer.seal(record).await.map_err(ArchiveError::from),
            None => Ok(record),
        }
    }

    /// Hands staged lines to the hot store. It is best effort: when it fails, the sealed day
    /// is loaded from the archive when it is finalized, so the drain goes on.
    async fn feed_hot(&self, lines: &[ChainedLine]) {
        let parsed: Result<Vec<HotLine>, HotError> = lines.iter().map(HotLine::try_from).collect();
        let fed = match parsed {
            Ok(parsed) => self.hot.insert(&parsed).await,
            Err(error) => Err(error),
        };
        if let Err(error) = fed {
            tracing::warn!(hot_behind = true, error = %error, "the hot store missed a batch");
        }
    }

    /// Finalizes every day before `today`, empty days too, and opens the chain of `today`.
    pub async fn roll(&mut self, ledger: &mut dyn Ledger, today: Day) -> Result<(), ArchiveError> {
        while self.writer.segment().day < today {
            let finished = self.writer.segment();
            let closing = Closing {
                segment: finished,
                genesis: self.genesis,
                generation: self.generation,
                chained: &self.chained,
            };
            self.genesis = finalize::finalize(&self.stores, ledger, closing).await?;
            let next = segment(next(finished.day), finished.shard);
            self.writer = ChainWriter::new(next, self.genesis);
            self.chained.clear();
        }
        Ok(())
    }

    /// Chains a batch at `now` and stages it, and returns the part to acknowledge. On failure
    /// nothing is chained. A clock that reads a day before the open one is refused: the
    /// record would land in the wrong day.
    pub async fn append(
        &mut self,
        batch: Vec<Queued>,
        now: Timestamp,
    ) -> Result<Option<PartAck>, ArchiveError> {
        if now.day() < self.day() {
            return Err(ArchiveError::ClockBehind {
                now: now.day(),
                open: self.day(),
            });
        }
        let mut writer = self.writer.clone();
        let mut lines = Vec::with_capacity(batch.len());
        let mut outbox = Vec::with_capacity(batch.len());
        for queued in batch {
            outbox.push(queued.id);
            let record = self.sealed(queued.record).await?;
            lines.push(writer.append(record, now)?);
        }
        let segment = writer.segment();
        let written = staging::write(
            &self.stores,
            segment,
            self.generation,
            &lines,
            outbox.clone(),
        );
        let Some(name) = written.await? else {
            return Ok(None);
        };
        self.chained.push(name.clone());
        self.writer = writer;
        self.feed_hot(&lines).await;
        self.forwarders.offer(&lines);
        Ok(Some(PartAck {
            shard: segment.shard,
            day: segment.day,
            name,
            outbox,
        }))
    }

    /// The day the chain is open for.
    pub fn day(&self) -> Day {
        self.writer.segment().day
    }

    pub fn generation(&self) -> i64 {
        self.generation
    }
}

fn segment(day: Day, shard: u32) -> Segment {
    Segment { day, shard }
}

/// The day after `day`. The last day there can be has no next one and stays open.
fn next(day: Day) -> Day {
    day.next().unwrap_or(day)
}

/// The writer that continues the accepted parts of a day.
fn resume(segment: Segment, genesis: Hash, parts: &[StagedPart]) -> ChainWriter {
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return ChainWriter::new(segment, genesis);
    };
    let end = ChainEnd {
        first_hash: first.first_hash,
        last_seq: last.last_seq,
        last_hash: last.last_hash,
    };
    ChainWriter::resume_at(segment, genesis, end)
}
