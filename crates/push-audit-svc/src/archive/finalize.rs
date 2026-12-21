//! Finalizing a day: its staged chain becomes sealed objects and a manifest in the locked
//! store. The parts are deleted only after the day reads back from there and verifies.
//!
//! The day is verified before anything is written, so a broken chain never reaches the
//! locked store. A new object starts with each hour, and when the text of one passes a size
//! bound. Every step can run again after a crash: an object or manifest that exists already
//! must hold exactly what would be written.

use chrono::Timelike;
use push_audit::record::RecordVersion;
use push_audit::{
    ArchiveDay, ArchiveObject, Hash, Manifest, ManifestObject, Segment, decode_line, verify_day,
};

use super::sealed::{Identity, ObjectKind, open, seal};
use super::staging::{self, StagedPart};
use super::{ArchiveError, Stores};
use crate::sink::{SinkError, TrailStore};

/// The text size after which the next part starts a new object.
const OBJECT_TEXT_BYTES: usize = 64 << 20;

/// `manifests/<shard>/<day>.json`.
pub fn manifest_name(segment: Segment) -> String {
    format!("manifests/{}/{}.json", segment.shard, segment.day)
}

/// Finalizes a day whose chain started at `genesis`, as drain `generation`, and returns the
/// hash of its manifest. Only the parts `chained` count: those this drainer recovered or
/// wrote. Any other part of the day is a late upload of an older drainer. It is reported as
/// stale and deleted, and its rows, never acknowledged, are drained again.
pub async fn finalize(
    stores: &Stores,
    segment: Segment,
    genesis: Hash,
    generation: i64,
    chained: &[String],
) -> Result<Hash, ArchiveError> {
    let parts = staging::read_named(stores, segment, chained).await?;
    let walked = staging::walk(segment.day, parts, Some(genesis))?;
    if let Some(stale) = walked.stale.first() {
        let reason = format!("{} does not continue the chain", stale.name);
        return Err(ArchiveError::Invalid(reason));
    }
    let objects = group(segment, &walked.accepted)?;
    let manifest = manifest(segment, genesis, &objects)?;
    verified(ArchiveDay {
        manifest: manifest.clone(),
        objects: objects.clone(),
    })?;
    for object in &objects {
        write_object(stores, segment, generation, object).await?;
    }
    write_manifest(&stores.locked, &manifest).await?;
    read_verified(stores, segment)
        .await?
        .filter(|day| day.manifest == manifest)
        .ok_or(ArchiveError::Differs(manifest_name(segment)))?;
    sync_day(&stores.locked, &manifest).await?;
    let listed = staging::list(&stores.staging, segment).await?;
    let late: Vec<String> = listed
        .into_iter()
        .filter(|name| !chained.contains(name))
        .collect();
    staging::delete(&stores.staging, chained, false).await?;
    staging::delete(&stores.staging, &late, true).await?;
    tracing::info!(day = %segment.day, records = manifest.records, "finalized");
    Ok(manifest.hash())
}

/// Syncs the objects and the manifest of a finalized day again. A run that crashed may have
/// written them without a sync, and they are about to replace the staged parts.
pub async fn sync_day(locked: &TrailStore, manifest: &Manifest) -> Result<(), ArchiveError> {
    for object in &manifest.objects {
        locked.sync(&object.name).await?;
    }
    let segment = Segment {
        day: manifest.day,
        shard: manifest.shard,
    };
    Ok(locked.sync(&manifest_name(segment)).await?)
}

/// The manifest of the latest finalized day of a shard.
pub async fn latest_manifest(
    locked: &TrailStore,
    shard: u32,
) -> Result<Option<Manifest>, ArchiveError> {
    let names = locked.list(&format!("manifests/{shard}")).await?;
    match names.last() {
        Some(name) => read_manifest(locked, name).await,
        None => Ok(None),
    }
}

/// A finalized day read back from the locked store and verified against its manifest.
/// `None` when the day has no manifest.
pub async fn read_verified(
    stores: &Stores,
    segment: Segment,
) -> Result<Option<ArchiveDay>, ArchiveError> {
    let Some(manifest) = read_manifest(&stores.locked, &manifest_name(segment)).await? else {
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

fn group(segment: Segment, parts: &[StagedPart]) -> Result<Vec<ArchiveObject>, ArchiveError> {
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
                    "days/{}/{}/{hour:02}-{:020}.jsonl.zst",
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

async fn write_manifest(locked: &TrailStore, manifest: &Manifest) -> Result<(), ArchiveError> {
    let name = manifest_name(Segment {
        day: manifest.day,
        shard: manifest.shard,
    });
    match locked.create(&name, manifest.encode().into_bytes()).await {
        Err(SinkError::Exists(_))
            if read_manifest(locked, &name).await? == Some(manifest.clone()) =>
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
