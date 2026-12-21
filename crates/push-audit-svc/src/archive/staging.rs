//! Staging: the sealed parts of days that are not finalized yet, in the unlocked store.
//!
//! Each drained batch becomes one part, named by the sequence number of its first record:
//! `staging/<shard>/<day>/<seq>.part`. A part is created once, so two writers that
//! continue the same chain collide on the name instead of forking it.

use std::collections::BTreeSet;

use push_audit::record::Day;
use push_audit::{ChainedLine, Segment};

use super::sealed::{open, seal};
use super::{ArchiveError, Stores};
use crate::sink::TrailStore;

/// One part read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedPart {
    pub name: String,
    /// The outbox rows whose records the part holds.
    pub outbox: Vec<i64>,
    /// The record lines, without line breaks.
    pub lines: Vec<String>,
}

fn shard_prefix(shard: u32) -> String {
    format!("staging/{shard}")
}

fn day_prefix(segment: Segment) -> String {
    format!("{}/{}", shard_prefix(segment.shard), segment.day)
}

/// Writes the chained lines of one batch as a new part.
pub async fn write(
    stores: &Stores,
    segment: Segment,
    lines: &[ChainedLine],
    outbox: Vec<i64>,
) -> Result<(), ArchiveError> {
    let Some(first) = lines.first() else {
        return Ok(());
    };
    let text: String = lines
        .iter()
        .map(|line| format!("{}\n", line.text))
        .collect();
    let sealed = seal(stores.keys.as_ref(), &text, outbox).await?;
    let name = format!("{}/{:020}.part", day_prefix(segment), first.seq);
    stores.staging.create(&name, sealed).await?;
    Ok(())
}

/// The days that have parts, oldest first.
pub async fn days(staging: &TrailStore, shard: u32) -> Result<Vec<Day>, ArchiveError> {
    let mut days = BTreeSet::new();
    for name in staging.list(&shard_prefix(shard)).await? {
        let day = name
            .split('/')
            .nth(2)
            .and_then(|day| day.parse::<Day>().ok())
            .ok_or_else(|| ArchiveError::Invalid(format!("{name} is not a staging part")))?;
        days.insert(day);
    }
    Ok(days.into_iter().collect())
}

/// The parts of a day, in chain order.
pub async fn read(stores: &Stores, segment: Segment) -> Result<Vec<StagedPart>, ArchiveError> {
    let mut parts = Vec::new();
    for name in stores.staging.list(&day_prefix(segment)).await? {
        let sealed =
            stores.staging.read(&name).await?.ok_or_else(|| {
                ArchiveError::Invalid(format!("{name} vanished while it was read"))
            })?;
        let opened = open(stores.keys.as_ref(), &sealed).await?;
        parts.push(StagedPart {
            name,
            outbox: opened.outbox,
            lines: opened.text.lines().map(str::to_string).collect(),
        });
    }
    Ok(parts)
}

/// Deletes the parts of a finalized day.
pub async fn delete(staging: &TrailStore, parts: &[StagedPart]) -> Result<(), ArchiveError> {
    for part in parts {
        staging.delete(&part.name).await?;
    }
    Ok(())
}
