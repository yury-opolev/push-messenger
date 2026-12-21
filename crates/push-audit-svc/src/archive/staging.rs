//! Staging: the sealed parts of days that are not finalized yet, in the unlocked store.
//!
//! Each drained batch becomes one part, named by the sequence number of its first record and
//! the drain generation that wrote it: `staging/<shard>/<day>/<seq>-<generation>.part`.
//!
//! A drainer that lost its lease may still finish an upload. Its part then forks the chain
//! or lands in a day that is already final. Reading a day therefore walks the chain from its
//! genesis, by sequence number and newest generation first. A part counts when it starts
//! where the chain stands and links to it. At a fork the newer generation wins. A part that
//! starts before where the chain stands, or is of an older generation than the part before
//! it, is stale: it is reported and never chained, and its rows were never acknowledged. A
//! gap or a broken link is no fork, so the walk stops there with an error.
//!
//! A part read back keeps only what the walk needs: fixed-size links, its outbox rows and a
//! fingerprint of its sealed bytes, never its records. [`text`] reads a part again when its
//! records are needed, and refuses it unless it has the same fingerprint. So no reader holds
//! a whole day of records in memory.

use std::collections::{BTreeSet, HashSet};

use chrono::Timelike;

use push_audit::record::Day;
use push_audit::{ChainedLine, Hash, Segment, decode_line};

use super::sealed::{Identity, ObjectKind, Opened, open, seal};
use super::{ArchiveError, Stores};
use crate::sink::TrailStore;

/// One part read back and checked, without its records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedPart {
    pub name: String,
    pub generation: i64,
    /// The outbox rows whose records the part holds, one for each line.
    pub outbox: Vec<i64>,
    /// The SHA-256 of the sealed bytes, which a part read again must still have.
    pub fingerprint: Hash,
    /// The hour of the day when the first record was chained.
    pub hour: u32,
    pub first_seq: u64,
    pub previous: Hash,
    pub first_hash: Hash,
    pub last_seq: u64,
    pub last_hash: Hash,
}

/// The parts of a day, split by the walk along its chain.
#[derive(Debug, Default)]
pub struct Walked {
    pub accepted: Vec<StagedPart>,
    pub stale: Vec<StagedPart>,
}

fn shard_prefix(shard: u32) -> String {
    format!("staging/{shard}")
}

fn day_prefix(segment: Segment) -> String {
    format!("{}/{}", shard_prefix(segment.shard), segment.day)
}

fn identity(segment: Segment, first_seq: u64, generation: i64) -> Identity {
    Identity {
        name: format!(
            "{}/{first_seq:020}-{generation:020}.part",
            day_prefix(segment)
        ),
        kind: ObjectKind::Part,
        day: segment.day,
        shard: segment.shard,
        generation,
    }
}

/// Writes the chained lines of one batch as a new part of `generation`, and returns its
/// name. A batch without lines writes nothing.
pub async fn write(
    stores: &Stores,
    segment: Segment,
    generation: i64,
    lines: &[ChainedLine],
    outbox: Vec<i64>,
) -> Result<Option<String>, ArchiveError> {
    let Some(first) = lines.first() else {
        return Ok(None);
    };
    let text: String = lines
        .iter()
        .map(|line| format!("{}\n", line.text))
        .collect();
    let identity = identity(segment, first.seq, generation);
    let name = identity.name.clone();
    let sealed = seal(stores.keys.as_ref(), &text, identity, outbox).await?;
    stores.staging.create(&name, sealed).await?;
    Ok(Some(name))
}

/// The days that have parts, oldest first.
pub async fn days(staging: &TrailStore, shard: u32) -> Result<Vec<Day>, ArchiveError> {
    let mut days = BTreeSet::new();
    for name in staging.list(&shard_prefix(shard)).await? {
        let day = name
            .split('/')
            .nth(2)
            .and_then(|day| day.parse::<Day>().ok())
            .ok_or_else(|| invalid(&name, &"is not a staging part"))?;
        days.insert(day);
    }
    Ok(days.into_iter().collect())
}

/// The names of the parts of a day.
pub async fn list(staging: &TrailStore, segment: Segment) -> Result<Vec<String>, ArchiveError> {
    Ok(staging.list(&day_prefix(segment)).await?)
}

/// The parts of a day, each checked against its name, by sequence number and newest
/// generation first.
pub async fn read(stores: &Stores, segment: Segment) -> Result<Vec<StagedPart>, ArchiveError> {
    let names = list(&stores.staging, segment).await?;
    read_named(stores, segment, &names).await
}

/// The parts `names` of a day, read and checked like [`read`] does.
pub async fn read_named(
    stores: &Stores,
    segment: Segment,
    names: &[String],
) -> Result<Vec<StagedPart>, ArchiveError> {
    let mut parts = Vec::new();
    for name in names.iter().cloned() {
        parts.push(read_part(stores, segment, name).await?.0);
    }
    parts.sort_by_key(|part| (part.first_seq, std::cmp::Reverse(part.generation)));
    Ok(parts)
}

/// The record lines of `part`, each ended by a line break, read again. The part must still be
/// what it was when it was first read.
pub async fn text(
    stores: &Stores,
    segment: Segment,
    part: &StagedPart,
) -> Result<String, ArchiveError> {
    let (again, lines) = read_part(stores, segment, part.name.clone()).await?;
    if again.fingerprint != part.fingerprint || again != *part {
        return Err(invalid(&part.name, &"changed since it was first read"));
    }
    Ok(lines.iter().map(|line| format!("{line}\n")).collect())
}

/// A part, checked, and its record lines.
async fn read_part(
    stores: &Stores,
    segment: Segment,
    name: String,
) -> Result<(StagedPart, Vec<String>), ArchiveError> {
    let sealed = stores
        .staging
        .read(&name)
        .await?
        .ok_or_else(|| invalid(&name, &"vanished while it was read"))?;
    let fingerprint = Hash::of(&[sealed.as_ref()]);
    let opened = open(stores.keys.as_ref(), &sealed, &name).await?;
    checked(segment, name, opened, fingerprint)
}

/// A part whose sealed identity matches its name, with one distinct outbox row for each of
/// its consecutive records of the segment, and its record lines.
fn checked(
    segment: Segment,
    name: String,
    opened: Opened,
    fingerprint: Hash,
) -> Result<(StagedPart, Vec<String>), ArchiveError> {
    let Opened {
        text,
        outbox,
        identity: sealed,
    } = opened;
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let records = lines
        .iter()
        .map(|line| decode_line(line).map_err(|error| invalid(&name, &error)))
        .collect::<Result<Vec<_>, _>>()?;
    let (Some(first), Some(last)) = (records.first(), records.last()) else {
        return Err(invalid(&name, &"holds no records"));
    };
    let distinct: HashSet<&i64> = outbox.iter().filter(|id| **id > 0).collect();
    let consecutive = records.iter().zip(first.seq..).all(|(record, seq)| {
        record.seq == seq && record.day == segment.day && record.shard == segment.shard
    });
    if sealed != identity(segment, first.seq, sealed.generation)
        || sealed.name != name
        || distinct.len() != lines.len()
        || outbox.len() != lines.len()
        || !consecutive
    {
        return Err(invalid(
            &name,
            &"does not match its name, records or outbox rows",
        ));
    }
    let part = StagedPart {
        generation: sealed.generation,
        fingerprint,
        hour: first.recorded_at.0.hour(),
        first_seq: first.seq,
        previous: first.prev_hash,
        first_hash: first.hash,
        last_seq: last.seq,
        last_hash: last.hash,
        name,
        outbox,
    };
    Ok((part, lines))
}

/// Walks the chain of `day` from `genesis`, or from its first part when the genesis is not
/// known yet. `parts` come in the order [`read`] gives.
pub fn walk(
    day: Day,
    parts: Vec<StagedPart>,
    genesis: Option<Hash>,
) -> Result<Walked, ArchiveError> {
    let mut walked = Walked::default();
    let (mut next_seq, mut last_hash, mut generation) = (1, genesis, 0);
    for part in parts {
        if part.first_seq < next_seq || part.generation < generation {
            walked.stale.push(part);
            continue;
        }
        if part.first_seq > next_seq || last_hash.is_some_and(|hash| hash != part.previous) {
            return Err(ArchiveError::Unverified {
                day,
                problems: format!("the staged chain breaks at {}", part.name),
            });
        }
        next_seq = part.last_seq + 1;
        last_hash = Some(part.last_hash);
        generation = part.generation;
        walked.accepted.push(part);
    }
    Ok(walked)
}

/// Deletes parts by name, and reports those that were stale.
pub async fn delete<'name>(
    staging: &TrailStore,
    names: impl IntoIterator<Item = &'name String>,
    stale: bool,
) -> Result<(), ArchiveError> {
    for name in names {
        if stale {
            tracing::warn!(
                part = name,
                "a stale staging part was ignored; its rows were never acknowledged"
            );
        }
        staging.delete(name).await?;
    }
    Ok(())
}

/// The names of `parts`.
pub fn names(parts: &[StagedPart]) -> Vec<String> {
    parts.iter().map(|part| part.name.clone()).collect()
}

fn invalid(name: &str, reason: &dyn std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(format!("{name} {reason}"))
}
