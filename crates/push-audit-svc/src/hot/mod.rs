//! The hot store: recent records in PostgreSQL, for fast export. The archive stays the record.
//!
//! The store sits behind three small traits, so the drain, the keeper and the export depend
//! on none of its storage. [`Hot::none`] does nothing and makes exports read the archive.
//! A day counts as loaded only when its marker exists: the marker is written after the day
//! was read back from the archive and verified against the ledger's manifest.

pub mod archive_query;
pub mod keeper;
mod line;
pub mod load;
mod none;
pub(crate) mod open;
pub mod postgres;
pub mod query;
pub mod rehydrate;
pub mod schema;
mod sql;
pub mod tables;

use std::sync::Arc;

use async_trait::async_trait;
use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use uuid::Uuid;

use crate::archive::ArchiveError;
use crate::archive::family_size::FamilySizes;

pub use line::{HotLine, Origin};
pub use none::NoHot;
pub use query::Query;

/// Why the hot store cannot serve.
#[derive(Debug, thiserror::Error)]
pub enum HotError {
    #[error("the hot store failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("the table store failed: {0}")]
    Tables(#[from] tables::TableError),
    /// A change that needs the lock of a day was asked without it, or after it was lost.
    #[error("the lock of {0} is not held")]
    NotLocked(Day),
    #[error("the hot store refused: {0}")]
    Refused(&'static str),
    /// The hot store is off. Exports read the archive.
    #[error("the hot store is off")]
    Disabled,
    #[error("a record line cannot be read: {0}")]
    Unreadable(String),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
}

/// A day that was loaded whole from its verified manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedDay {
    pub day: Day,
    pub shard: u32,
    pub manifest: Hash,
    pub records: u64,
    /// Set for a day that was loaded back on request: when it is dropped again.
    pub rehydrated_until: Option<Timestamp>,
}

/// A partition of the hot store: its day, its size, and the manifest it was loaded from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotDay {
    pub day: Day,
    pub bytes: u64,
    pub manifest: Option<Hash>,
    /// Set for a day that was loaded back on request: when it is dropped again.
    pub rehydrated_until: Option<Timestamp>,
}

#[async_trait]
pub trait HotWriter: Send + Sync {
    /// Stores the lines. A line that is stored already is left as it is.
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError>;

    /// Marks a day as loaded from its manifest.
    async fn mark_loaded(&self, day: &LoadedDay) -> Result<(), HotError>;
}

#[async_trait]
pub trait HotReader: Send + Sync {
    /// The lines that may match `query`, by day, shard and sequence number. A superset is
    /// allowed: [`query::Matcher`] decides.
    async fn candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError>;

    /// Every line of one day of one shard, in sequence order, as the archive holds them.
    async fn day_lines(&self, day: Day, shard: u32) -> Result<Vec<String>, HotError>;

    /// The days of the range that have a marker, with the manifest each was loaded from.
    async fn loaded_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError>;
}

/// The right to load one day. Dropping it lets another loader take the day.
pub struct DayLock {
    _held: Box<dyn Send + Sync>,
}

impl DayLock {
    /// A lock that holds nothing, for a store that is off.
    pub fn free() -> DayLock {
        DayLock {
            _held: Box::new(()),
        }
    }

    pub(crate) fn held(guard: impl Send + Sync + 'static) -> DayLock {
        DayLock {
            _held: Box::new(guard),
        }
    }
}

#[async_trait]
pub trait HotMaintenance: Send + Sync {
    /// Makes sure each day from `from` to `to` has a partition.
    async fn ensure_days(&self, from: Day, to: Day) -> Result<(), HotError>;

    /// The partitions that exist, oldest first.
    async fn days(&self) -> Result<Vec<HotDay>, HotError>;

    /// Takes the lock to load `day`, or `None` when another loader holds it.
    async fn try_lock_day(&self, day: Day) -> Result<Option<DayLock>, HotError>;

    /// Empties a day: its lines and its marker go, and an empty partition stays.
    async fn reset_day(&self, day: Day) -> Result<(), HotError>;

    /// Moves the end of a loan later, never earlier, and returns the end that counts. `None`
    /// when the day is not a loan.
    async fn extend_loan(&self, day: Day, until: Timestamp) -> Result<Option<Timestamp>, HotError>;

    /// Drops a loan whose end has passed, as one step, so a loan that was extended meanwhile
    /// stays. `false` when nothing was dropped.
    async fn drop_expired_loan(&self, day: Day) -> Result<bool, HotError>;

    /// Drops the partition and the marker of a day that has a marker.
    async fn drop_day(&self, day: Day) -> Result<(), HotError>;

    /// The bytes and records of the lines each family holds.
    async fn family_sizes(&self) -> Result<FamilySizes, HotError>;

    /// Deletes the lines of `subject` before `before`, whose retention is over. Returns how
    /// many it deleted.
    async fn expire_subject(&self, subject: Uuid, before: Day) -> Result<u64, HotError>;
}

/// The hot store as the drain, the keeper and the export use it.
#[derive(Clone)]
pub struct Hot {
    writer: Arc<dyn HotWriter>,
    reader: Arc<dyn HotReader>,
    maintenance: Arc<dyn HotMaintenance>,
}

impl Hot {
    pub fn new(
        writer: Arc<dyn HotWriter>,
        reader: Arc<dyn HotReader>,
        maintenance: Arc<dyn HotMaintenance>,
    ) -> Hot {
        Hot {
            writer,
            reader,
            maintenance,
        }
    }

    /// No hot store: every write is accepted and dropped.
    pub fn none() -> Hot {
        let none = Arc::new(NoHot);
        Hot::new(none.clone(), none.clone(), none)
    }

    pub fn writer(&self) -> Arc<dyn HotWriter> {
        self.writer.clone()
    }

    pub fn reader(&self) -> Arc<dyn HotReader> {
        self.reader.clone()
    }

    pub fn maintenance(&self) -> Arc<dyn HotMaintenance> {
        self.maintenance.clone()
    }
}
