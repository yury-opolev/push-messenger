//! Finalizing a day: its staged chain becomes sealed objects and a manifest in the locked
//! store, and the ledger records the day. The parts are deleted only after that.
//!
//! The day is verified before anything is written, so a broken chain never reaches the
//! locked store. A new object starts with each hour, and when the text of one passes a size
//! bound. Objects and manifests are named by the drain generation that wrote them. A former
//! drainer may still publish its own manifest, but only the one whose hash the ledger records
//! counts. Every step can run again after a crash: an object or manifest that exists already
//! must hold exactly what would be written.

use chrono::Timelike;
use push_audit::record::RecordVersion;
use push_audit::{
    ArchiveDay, ArchiveObject, Hash, Manifest, ManifestObject, Segment, decode_line, verify_day,
};

use super::ledger::{FinalizedDay, Ledger};
use super::marker;
use super::sealed::{Identity, ObjectKind, open, seal};
use super::staging::{self, StagedPart};
use super::{ArchiveError, Stores};
use crate::sink::{SinkError, TrailStore};

/// The text size after which the next part starts a new object.
const OBJECT_TEXT_BYTES: usize = 64 << 20;

/// `manifests/<shard>/<day>/<generation>.json`.
pub fn manifest_name(segment: Segment, generation: i64) -> String {
    format!(
        "manifests/{}/{}/{generation:020}.json",
        segment.shard, segment.day
    )
}

/// A day to finalize: its chain's genesis, the drain generation, and the parts it chained.
#[derive(Clone, Copy, Debug)]
pub struct Closing<'parts> {
    pub segment: Segment,
    pub genesis: Hash,
    pub generation: i64,
    /// The parts this drainer recovered or wrote. Only they count.
    pub chained: &'parts [String],
}

/// Finalizes a day and returns the hash of its manifest. Any part of the day that is not
/// chained is a late upload of a former drainer. It is reported as stale and deleted, and its
/// rows, never acknowledged, are drained again.
pub async fn finalize(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    closing: Closing<'_>,
) -> Result<Hash, ArchiveError> {
    let Closing {
        segment,
        genesis,
        generation,
        chained,
    } = closing;
    let parts = staging::read_named(stores, segment, chained).await?;
    let walked = staging::walk(segment.day, parts, Some(genesis))?;
    if let Some(stale) = walked.stale.first() {
        let reason = format!("{} does not continue the chain", stale.name);
        return Err(ArchiveError::Invalid(reason));
    }
    let objects = group(segment, generation, &walked.accepted)?;
    let manifest = manifest(segment, genesis, &objects)?;
    verified(ArchiveDay {
        manifest: manifest.clone(),
        objects: objects.clone(),
    })?;
    publish(stores, generation, &objects, &manifest).await?;
    let finalized = FinalizedDay {
        shard: segment.shard,
        day: segment.day,
        manifest: manifest.hash(),
        generation,
        parts: chained.to_vec(),
    };
    ledger.finalize(&finalized).await?;
    marker::write(&stores.locked, &finalized).await?;
    let listed = staging::list(&stores.staging, segment).await?;
    let late: Vec<String> = listed
        .into_iter()
        .filter(|name| !chained.contains(name))
        .collect();
    staging::delete(&stores.staging, chained, false).await?;
    staging::delete(&stores.staging, &late, true).await?;
    tracing::info!(day = %segment.day, records = manifest.records, "finalized");
    Ok(finalized.manifest)
}

/// Writes the objects and the manifest of `generation`, reads them back, verifies and syncs
/// them.
async fn publish(
    stores: &Stores,
    generation: i64,
    objects: &[ArchiveObject],
    manifest: &Manifest,
) -> Result<(), ArchiveError> {
    let segment = Segment {
        day: manifest.day,
        shard: manifest.shard,
    };
    for object in objects {
        write_object(stores, segment, generation, object).await?;
    }
    let name = manifest_name(segment, generation);
    write_manifest(&stores.locked, &name, manifest).await?;
    read_verified(stores, segment, &name)
        .await?
        .filter(|day| day.manifest == *manifest)
        .ok_or(ArchiveError::Differs(name.clone()))?;
    sync_day(&stores.locked, manifest, &name).await
}

/// The day that the ledger records as finalized, read back, verified against the recorded
/// hash and synced again. Manifests of former drainers for that day are reported and ignored.
pub async fn official(
    stores: &Stores,
    recorded: &FinalizedDay,
) -> Result<ArchiveDay, ArchiveError> {
    let segment = Segment {
        day: recorded.day,
        shard: recorded.shard,
    };
    let name = manifest_name(segment, recorded.generation);
    let day = read_verified(stores, segment, &name)
        .await?
        .filter(|day| day.manifest.hash() == recorded.manifest)
        .ok_or_else(|| ArchiveError::Differs(name.clone()))?;
    sync_day(&stores.locked, &day.manifest, &name).await?;
    let folder = format!("manifests/{}/{}", segment.shard, segment.day);
    for other in stores.locked.list(&folder).await? {
        if other == name {
            continue;
        }
        tracing::warn!(
            manifest = other,
            "a manifest of a former drainer is ignored"
        );
    }
    Ok(day)
}

/// Syncs the objects and the manifest `name` of a day again. A run that crashed may have
/// written them without a sync.
pub async fn sync_day(
    locked: &TrailStore,
    manifest: &Manifest,
    name: &str,
) -> Result<(), ArchiveError> {
    for object in &manifest.objects {
        locked.sync(&object.name).await?;
    }
    Ok(locked.sync(name).await?)
}

/// The day of `segment` whose manifest is `name`, read back from the locked store and
/// verified. `None` when there is no such manifest.
async fn read_verified(
    stores: &Stores,
    segment: Segment,
    name: &str,
) -> Result<Option<ArchiveDay>, ArchiveError> {
    let Some(manifest) = read_manifest(&stores.locked, name).await? else {
        return Ok(None);
    };
    let mut objects = Vec::new();
    for listed in &manifest.objects {
        objects.push(read_object(stores, segment, &listed.name).await?);
    }
    let day = ArchiveDay { manifest, objects };
    verified(day.clone())?;
    Ok(Some(day))
}

fn group(
    segment: Segment,
    generation: i64,
    parts: &[StagedPart],
) -> Result<Vec<ArchiveObject>, ArchiveError> {
    let mut objects: Vec<(u32, ArchiveObject)> = Vec::new();
    for part in parts {
        let Some(first) = part.lines.first() else {
            continue;
        };
        let hour = decode_line(first).map_err(invalid)?.recorded_at.0.hour();
        let text: String = part.lines.iter().map(|line| format!("{line}\n")).collect();
        match objects.last_mut() {
            Some((open_hour, object))
                if *open_hour == hour && object.text.len() < OBJECT_TEXT_BYTES =>
            {
                object.text.push_str(&text);
            }
            _ => {
                let name = format!(
                    "days/{}/{}/{generation:020}/{hour:02}-{:020}.jsonl.zst",
                    segment.shard, segment.day, part.first_seq
                );
                objects.push((hour, ArchiveObject { name, text }));
            }
        }
    }
    Ok(objects.into_iter().map(|(_, object)| object).collect())
}

fn manifest(
    segment: Segment,
    genesis: Hash,
    objects: &[ArchiveObject],
) -> Result<Manifest, ArchiveError> {
    let described: Vec<ManifestObject> = objects
        .iter()
        .map(|object| ManifestObject::describe(&object.name, &object.text))
        .collect();
    let hash_of = |line: Option<&str>| {
        line.map(|line| decode_line(line).map(|record| record.hash))
            .transpose()
            .map_err(invalid)
    };
    Ok(Manifest {
        v: RecordVersion,
        day: segment.day,
        shard: segment.shard,
        previous: genesis,
        records: described.iter().map(|object| object.records).sum(),
        objects: described,
        first_hash: hash_of(
            objects
                .first()
                .and_then(|object| object.text.lines().next()),
        )?,
        last_hash: hash_of(objects.last().and_then(|object| object.text.lines().last()))?,
    })
}

async fn write_object(
    stores: &Stores,
    segment: Segment,
    generation: i64,
    object: &ArchiveObject,
) -> Result<(), ArchiveError> {
    let identity = Identity {
        name: object.name.clone(),
        kind: ObjectKind::Archive,
        day: segment.day,
        shard: segment.shard,
        generation,
    };
    let sealed = seal(stores.keys.as_ref(), &object.text, identity, Vec::new()).await?;
    match stores.locked.create(&object.name, sealed).await {
        Err(SinkError::Exists(_))
            if read_object(stores, segment, &object.name).await? == *object =>
        {
            Ok(())
        }
        Err(SinkError::Exists(name)) => Err(ArchiveError::Differs(name)),
        written => Ok(written?),
    }
}

/// An archive object of `segment`, opened under its name.
async fn read_object(
    stores: &Stores,
    segment: Segment,
    name: &str,
) -> Result<ArchiveObject, ArchiveError> {
    let sealed = stores
        .locked
        .read(name)
        .await?
        .ok_or_else(|| ArchiveError::Missing(name.into()))?;
    let opened = open(stores.keys.as_ref(), &sealed, name).await?;
    let identity = &opened.identity;
    if identity.kind != ObjectKind::Archive
        || identity.day != segment.day
        || identity.shard != segment.shard
    {
        return Err(ArchiveError::Invalid(format!("{name} is not of its day")));
    }
    Ok(ArchiveObject {
        name: name.into(),
        text: opened.text,
    })
}

async fn write_manifest(
    locked: &TrailStore,
    name: &str,
    manifest: &Manifest,
) -> Result<(), ArchiveError> {
    match locked.create(name, manifest.encode().into_bytes()).await {
        Err(SinkError::Exists(_))
            if read_manifest(locked, name).await? == Some(manifest.clone()) =>
        {
            Ok(())
        }
        Err(SinkError::Exists(name)) => Err(ArchiveError::Differs(name)),
        written => Ok(written?),
    }
}

pub async fn read_manifest(
    locked: &TrailStore,
    name: &str,
) -> Result<Option<Manifest>, ArchiveError> {
    let Some(bytes) = locked.read(name).await? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes).map_err(invalid)?;
    Manifest::decode(text).map(Some).map_err(invalid)
}

/// Succeeds when the day verifies against the genesis its manifest links to.
fn verified(day: ArchiveDay) -> Result<(), ArchiveError> {
    let verification = verify_day(day.manifest.previous, &day);
    if verification.problems.is_empty() {
        return Ok(());
    }
    let problems: Vec<String> = verification
        .problems
        .iter()
        .map(ToString::to_string)
        .collect();
    Err(ArchiveError::Unverified {
        day: day.manifest.day,
        problems: problems.join("; "),
    })
}

fn invalid(reason: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(reason.to_string())
}
