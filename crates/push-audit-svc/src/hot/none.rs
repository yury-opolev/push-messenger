//! The hot store that is off: it accepts every write, holds nothing, and cannot be read.

use async_trait::async_trait;
use push_audit::record::{Day, Timestamp};
use uuid::Uuid;

use crate::archive::family_size::FamilySizes;

use super::{
    DayLock, HotDay, HotError, HotLine, HotMaintenance, HotReader, HotWriter, LoadedDay, Query,
};

pub struct NoHot;

#[async_trait]
impl HotWriter for NoHot {
    async fn insert(&self, _: &[HotLine]) -> Result<(), HotError> {
        Ok(())
    }

    async fn mark_loaded(&self, _: &LoadedDay) -> Result<(), HotError> {
        Ok(())
    }
}

#[async_trait]
impl HotReader for NoHot {
    async fn candidates(&self, _: &Query) -> Result<Vec<HotLine>, HotError> {
        Err(HotError::Disabled)
    }

    async fn day_lines(&self, _: Day, _: u32) -> Result<Vec<String>, HotError> {
        Err(HotError::Disabled)
    }

    async fn loaded_days(&self, _: Day, _: Day) -> Result<Vec<LoadedDay>, HotError> {
        Err(HotError::Disabled)
    }
}

#[async_trait]
impl HotMaintenance for NoHot {
    async fn ensure_days(&self, _: Day, _: Day) -> Result<(), HotError> {
        Ok(())
    }

    async fn days(&self) -> Result<Vec<HotDay>, HotError> {
        Ok(Vec::new())
    }

    async fn try_lock_day(&self, _: Day) -> Result<Option<DayLock>, HotError> {
        Ok(Some(DayLock::free()))
    }

    async fn reset_day(&self, _: Day) -> Result<(), HotError> {
        Ok(())
    }

    async fn extend_loan(&self, _: Day, _: Timestamp) -> Result<Option<Timestamp>, HotError> {
        Ok(None)
    }

    async fn drop_expired_loan(&self, _: Day) -> Result<bool, HotError> {
        Ok(false)
    }

    async fn drop_day(&self, _: Day) -> Result<(), HotError> {
        Ok(())
    }

    async fn family_sizes(&self) -> Result<FamilySizes, HotError> {
        Ok(FamilySizes::default())
    }

    async fn expire_subject(&self, _: Uuid, _: Day) -> Result<u64, HotError> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests;
