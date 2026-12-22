//! Finalizing a day: its staged chain becomes sealed objects and a manifest in the locked
//! store, and the ledger records the day. The parts are deleted only after that.
//!
//! The day is never held in memory as a whole. A first pass builds each object in turn from
//! the staged parts, walks its chain and keeps only its description. So the manifest is
//! verified before anything is written, and a broken chain never reaches the locked store. A
//! second pass builds the objects again and writes them, and a third reads them back one at a
//! time and verifies the day against its manifest. Objects and manifests are named by the
//! drain generation that wrote them. A former drainer may still publish its own manifest, but
//! only the one whose hash the ledger records counts. Every step can run again after a crash:
//! an object or manifest that exists already must hold exactly what would be written.

use push_audit::record::RecordVersion;
use push_audit::{ChainCheck, DayCheck, Hash, Manifest, ManifestObject, Problem, Segment};

use super::family_size::FamilySizes;
use super::ledger::{FinalizedDay, Ledger};
use super::marker;
use super::objects::{
    OBJECT_TEXT_BYTES, Source, read_manifest, read_object, write_manifest, write_object,
};
use super::staging;
use super::{ArchiveError, Stores};
use crate::sink::{Availability, TrailStore};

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
    let attempt = stores.attempt();
    let stores = &attempt;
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
    let source = Source {
        stores,
        segment,
        generation,
        parts: &walked.accepted,
        object_bytes: OBJECT_TEXT_BYTES,
    };
    let (manifest, sizes) = plan(source, genesis).await?;
    publish(source, &manifest).await?;
    let finalized = FinalizedDay {
        shard: segment.shard,
        day: segment.day,
        manifest: manifest.hash(),
        generation,
        parts: chained.to_vec(),
    };
    ledger.finalize(&finalized).await?;
    ledger
        .record_sizes(segment.shard, segment.day, &sizes)
        .await?;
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

/// The manifest of the day and the sizes of its families, from a pass that builds each object,
/// walks its chain and keeps only its description. A chain with a problem is refused.
async fn plan(source: Source<'_>, genesis: Hash) -> Result<(Manifest, FamilySizes), ArchiveError> {
    let segment = source.segment;
    let mut chain = ChainCheck::new(segment, genesis);
    let mut described = Vec::new();
    let mut sizes = FamilySizes::default();
    let mut objects = source.objects();
    while let Some(object) = objects.next().await? {
        chain.object(&object);
        sizes.add_text(&object.text);
        described.push(ManifestObject::describe(&object.name, &object.text));
    }
    checked(segment.day, chain.problems())?;
    let manifest = Manifest {
        v: RecordVersion,
        day: segment.day,
        shard: segment.shard,
        previous: genesis,
        objects: described,
        records: chain.records(),
        first_hash: chain.first_hash(),
        last_hash: chain.last_hash(),
    };
    Ok((manifest, sizes))
}

/// Builds the objects again and writes them, each only when it is the one the manifest
/// describes. Then writes the manifest, reads the day back, verifies and syncs it.
async fn publish(source: Source<'_>, manifest: &Manifest) -> Result<(), ArchiveError> {
    let Source {
        stores,
        segment,
        generation,
        ..
    } = source;
    let mut objects = source.objects();
    let mut listed = manifest.objects.iter();
    while let Some(object) = objects.next().await? {
        if listed.next() != Some(&ManifestObject::describe(&object.name, &object.text)) {
            return Err(ArchiveError::Differs(object.name));
        }
        write_object(stores, segment, generation, &object).await?;
    }
    let name = manifest_name(segment, generation);
    if listed.next().is_some() {
        return Err(ArchiveError::Differs(name));
    }
    write_manifest(&stores.locked, &name, manifest).await?;
    read_verified(stores, segment, &name)
        .await?
        .filter(|read| read == manifest)
        .ok_or(ArchiveError::Differs(name.clone()))?;
    sync_day(&stores.locked, manifest, &name).await
}

/// The manifest of the day that the ledger records as finalized. The day is read back and
/// verified against the recorded hash, and synced again. Manifests of former drainers for
/// that day are reported and ignored.
pub async fn official(stores: &Stores, recorded: &FinalizedDay) -> Result<Manifest, ArchiveError> {
    let attempt = stores.attempt();
    let stores = &attempt;
    let segment = Segment {
        day: recorded.day,
        shard: recorded.shard,
    };
    let name = manifest_name(segment, recorded.generation);
    let manifest = read_verified(stores, segment, &name)
        .await?
        .ok_or_else(|| ArchiveError::Missing(name.clone()))?;
    if manifest.hash() != recorded.manifest {
        return Err(ArchiveError::Differs(name));
    }
    sync_day(&stores.locked, &manifest, &name).await?;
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
    Ok(manifest)
}

/// The manifest of the day that the ledger records as finalized, read from the archive and
/// checked against the recorded hash. Unlike [`official`], it does not read the day's objects:
/// it is enough to verify lines that another store holds against it.
pub async fn recorded_manifest(
    stores: &Stores,
    recorded: &FinalizedDay,
) -> Result<Manifest, ArchiveError> {
    let segment = Segment {
        day: recorded.day,
        shard: recorded.shard,
    };
    let name = manifest_name(segment, recorded.generation);
    if stores.locked.availability(&name).await? != Availability::Readable {
        return Err(ArchiveError::Rehydrating(name));
    }
    let manifest = read_manifest(&stores.locked, &name)
        .await?
        .ok_or_else(|| ArchiveError::Missing(name.clone()))?;
    match manifest.hash() == recorded.manifest {
        true => Ok(manifest),
        false => Err(ArchiveError::Differs(name)),
    }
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

/// The manifest `name` of `segment`, with its day read back from the locked store one object
/// at a time and verified. `None` when there is no such manifest.
async fn read_verified(
    stores: &Stores,
    segment: Segment,
    name: &str,
) -> Result<Option<Manifest>, ArchiveError> {
    let Some(manifest) = read_manifest(&stores.locked, name).await? else {
        return Ok(None);
    };
    let mut check = DayCheck::new(manifest.previous, manifest.clone());
    while let Some(next) = check.next_name().map(str::to_string) {
        check.object(&read_object(stores, segment, &next).await?);
    }
    checked(manifest.day, &check.finish().problems)?;
    Ok(Some(manifest))
}

/// Succeeds when nothing was found wrong with the day.
fn checked(day: push_audit::record::Day, problems: &[Problem]) -> Result<(), ArchiveError> {
    if problems.is_empty() {
        return Ok(());
    }
    let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
    Err(ArchiveError::Unverified {
        day,
        problems: problems.join("; "),
    })
}
