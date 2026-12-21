//! The hot store in Azure Table Storage.
//!
//! Lines live in month tables, by conversation and by actor, so a whole month goes with one
//! table deletion. A day entity holds the day's generation, its lease, its loan and its size.
//! A reset starts the next generation: the lines of the old one stop counting at once and go
//! with their month table. The lock of a day is a lease on its entity.
//!
//! Every change that needs the lock names the version of the day entity, so a loader that lost
//! its lease fails at its next change and cannot mark a day it did not finish. The archive stays
//! the record: the export verifies hot lines against the manifest and never trusts them.

mod days;
mod expire;
mod lease;
mod prune;
mod read;
mod resolve;
mod sizes;
mod state;
mod write;

pub mod auth;
mod batch;
pub mod layout;
#[cfg(test)]
mod memory;
pub mod rest;
pub mod store;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use push_audit::record::{Day, Timestamp};
use uuid::Uuid;

use self::lease::Held;
use super::{
    DayLock, Hot, HotDay, HotError, HotLine, HotMaintenance, HotReader, HotWriter, LoadedDay, Query,
};
use crate::archive::Stores;
use crate::archive::family_size::FamilySizes;

pub use auth::TablesCredential;
pub use rest::AzureTables;
pub use store::{TableError, TableStore};

/// The hot store over a table service. The archive's stores resolve the lines that are too
/// big for an entity.
pub struct TableHot {
    store: Arc<dyn TableStore>,
    stores: Stores,
    held: Held,
    /// How often a held lease is renewed.
    renew_every: std::time::Duration,
}

impl Hot {
    /// The hot store in Azure Table Storage, or any other [`TableStore`].
    pub fn tables(store: Arc<dyn TableStore>, stores: Stores) -> Hot {
        let tables = Arc::new(TableHot {
            store,
            stores,
            held: Held::default(),
            renew_every: lease::RENEW_EVERY,
        });
        Hot::new(tables.clone(), tables.clone(), tables)
    }
}

#[async_trait]
impl HotWriter for TableHot {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        self.insert_lines(lines).await
    }

    /// Needs the lock of the day, which [`crate::hot::load::load_until`] holds.
    async fn mark_loaded(&self, day: &LoadedDay) -> Result<(), HotError> {
        self.mark_day(day).await
    }
}

#[async_trait]
impl HotReader for TableHot {
    async fn candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError> {
        self.find_candidates(query).await
    }

    async fn day_lines(&self, day: Day, shard: u32) -> Result<Vec<String>, HotError> {
        self.lines_of_day(day, shard).await
    }

    async fn loaded_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError> {
        self.marked_days(from, to).await
    }
}

#[async_trait]
impl HotMaintenance for TableHot {
    async fn ensure_days(&self, from: Day, to: Day) -> Result<(), HotError> {
        self.ensure_range(from, to).await
    }

    async fn days(&self) -> Result<Vec<HotDay>, HotError> {
        self.list_days().await
    }

    async fn try_lock_day(&self, day: Day) -> Result<Option<DayLock>, HotError> {
        self.lock_day(day).await
    }

    /// Needs the lock of the day.
    async fn reset_day(&self, day: Day) -> Result<(), HotError> {
        self.reset(day).await
    }

    async fn extend_loan(&self, day: Day, until: Timestamp) -> Result<Option<Timestamp>, HotError> {
        self.extend(day, until).await
    }

    async fn drop_expired_loan(&self, day: Day) -> Result<bool, HotError> {
        self.drop_loan(day).await
    }

    async fn drop_day(&self, day: Day) -> Result<(), HotError> {
        self.drop_marked(day).await
    }

    async fn family_sizes(&self) -> Result<FamilySizes, HotError> {
        self.sizes().await
    }

    async fn expire_subject(&self, subject: Uuid, before: Day) -> Result<u64, HotError> {
        self.expire(subject, before).await
    }
}
