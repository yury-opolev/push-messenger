//! Commit markers: the archive's own record of the days the ledger committed.
//!
//! After the ledger commits a finalized day, push-audit writes `committed/<shard>/<day>.json`
//! to the locked store, with the manifest hash and the generation. A former drainer's manifest
//! never gets one. So the archive shows which days were committed, even when the database is
//! restored to an earlier point. A marker that the ledger does not match means the ledger is
//! behind the archive, and push-audit refuses to chain.

use std::collections::BTreeMap;

use push_audit::Hash;
use push_audit::record::Day;
use serde::{Deserialize, Serialize};

use super::ArchiveError;
use super::ledger::{FinalizedDay, Ledger};
use crate::sink::{SinkError, TrailStore};

/// What a commit marker says: the manifest the ledger committed for the day, and the drain
/// generation that wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Committed {
    pub manifest: Hash,
    pub generation: i64,
}

/// `committed/<shard>/<day>.json`.
pub fn marker_name(shard: u32, day: Day) -> String {
    format!("committed/{shard}/{day}.json")
}

/// Writes and syncs the marker of a day the ledger committed. A marker that exists already
/// must say the same. The marker is read back before its sync, so the sync checks the lock of
/// the version that was read.
pub async fn write(locked: &TrailStore, recorded: &FinalizedDay) -> Result<(), ArchiveError> {
    let locked = &locked.attempt();
    let name = marker_name(recorded.shard, recorded.day);
    let marker = Committed {
        manifest: recorded.manifest,
        generation: recorded.generation,
    };
    let text = serde_json::to_vec(&marker).map_err(|error| invalid(&name, &error))?;
    match locked.create(&name, text).await {
        Ok(()) | Err(SinkError::Exists(_)) => {}
        Err(error) => return Err(error.into()),
    }
    if read(locked, &name).await? != marker {
        return Err(behind(&name));
    }
    Ok(locked.sync(&name).await?)
}

/// The commit markers of `shard` by day.
pub async fn committed(
    locked: &TrailStore,
    shard: u32,
) -> Result<BTreeMap<Day, Committed>, ArchiveError> {
    let mut found = BTreeMap::new();
    for name in locked.list(&format!("committed/{shard}")).await? {
        found.insert(marker_day(&name)?, read(locked, &name).await?);
    }
    Ok(found)
}

fn marker_day(name: &str) -> Result<Day, ArchiveError> {
    name.rsplit('/')
        .next()
        .and_then(|file| file.strip_suffix(".json"))
        .and_then(|day| day.parse::<Day>().ok())
        .ok_or_else(|| invalid(name, &"is not a commit marker"))
}

/// Refuses markers that the ledger does not match: of a day after the ledger's latest, or
/// with another manifest or generation. Then writes the marker of the latest recorded day, in
/// case a crash came between the commit and the marker.
pub async fn reconcile(
    locked: &TrailStore,
    ledger: &mut dyn Ledger,
    shard: u32,
    latest: Option<&FinalizedDay>,
) -> Result<(), ArchiveError> {
    for name in locked.list(&format!("committed/{shard}")).await? {
        let day = marker_day(&name)?;
        let recorded = match latest {
            Some(latest) if day <= latest.day => ledger.finalized_day(shard, day).await?,
            _ => None,
        };
        let marker = read(locked, &name).await?;
        let matches = recorded.is_some_and(|recorded| {
            (recorded.manifest, recorded.generation) == (marker.manifest, marker.generation)
        });
        if !matches {
            return Err(behind(&name));
        }
    }
    match latest {
        Some(latest) => write(locked, latest).await,
        None => Ok(()),
    }
}

async fn read(locked: &TrailStore, name: &str) -> Result<Committed, ArchiveError> {
    let bytes = locked
        .read(name)
        .await?
        .ok_or_else(|| ArchiveError::Missing(name.into()))?;
    serde_json::from_slice(&bytes).map_err(|error| invalid(name, &error))
}

fn behind(name: &str) -> ArchiveError {
    ArchiveError::LedgerBehind(format!(
        "the ledger is behind the archive, which holds the commit marker {name}; restore the \
         ledger and the archive from the same point"
    ))
}

fn invalid(name: &str, reason: &dyn std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(format!("{name} {reason}"))
}
