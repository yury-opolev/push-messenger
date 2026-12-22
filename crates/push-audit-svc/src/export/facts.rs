//! The facts that plan an export: what the ledger and the hot store say about the range.

use std::collections::BTreeMap;

use push_audit::record::Day;

use super::plan::{DayFacts, DayRange};
use super::report::Anchor;
use crate::archive::ArchiveError;
use crate::archive::ledger::Ledger;
use crate::hot::{HotError, HotReader};

/// Reads the ledger and the hot store for `range`. A hot store that is off or cannot answer
/// is left out: its days come from the archive.
pub async fn collect(
    ledger: &mut dyn Ledger,
    hot: &dyn HotReader,
    shard: u32,
    range: DayRange,
    today: Day,
) -> Result<DayFacts, ArchiveError> {
    let chain_start = ledger.chain_start(shard).await?.map(|start| start.day);
    let mut finalized = BTreeMap::new();
    for day in range.days() {
        if let Some(recorded) = ledger.finalized_day(shard, day).await? {
            finalized.insert(day, recorded.manifest);
        }
    }
    let (hot_enabled, hot_marked) = match hot.loaded_days(range.from, range.to).await {
        Ok(loaded) => {
            let marked = loaded.into_iter().filter(|day| day.shard == shard);
            (true, marked.map(|day| (day.day, day.manifest)).collect())
        }
        Err(HotError::Disabled) => (false, BTreeMap::new()),
        Err(error) => {
            tracing::warn!(hot_behind = true, error = %error, "the export reads the archive");
            (false, BTreeMap::new())
        }
    };
    Ok(DayFacts {
        chain_start,
        finalized,
        hot_marked,
        hot_enabled,
        today,
    })
}

/// The latest manifest of the ledger: what a verified export is anchored to.
pub async fn anchor(ledger: &mut dyn Ledger, shard: u32) -> Result<Option<Anchor>, ArchiveError> {
    let latest = ledger.latest_day(shard).await?;
    Ok(latest.map(|day| Anchor {
        day: day.day,
        manifest: day.manifest,
    }))
}
