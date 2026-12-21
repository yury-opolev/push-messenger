//! The objects of a finalized day in the locked store, and its manifest.
//!
//! [`Objects`] builds a day's objects from its staged parts, one object at a time. A new
//! object starts with each hour, and once the text of one passes a size bound. So a reader
//! holds at most one object and one part, never the whole day. An object or manifest that
//! exists already must hold exactly what would be written.

use push_audit::{ArchiveObject, Manifest, Segment};

use super::sealed::{Identity, ObjectKind, open, seal};
use super::staging::{self, StagedPart};
use super::{ArchiveError, Stores};
use crate::sink::{SinkError, TrailStore};

/// The text size after which the next part starts a new object. An object holds at most this
/// much text and one part more.
pub const OBJECT_TEXT_BYTES: usize = 64 << 20;

/// The accepted parts of a day that become its objects, as drain `generation` names them.
#[derive(Clone, Copy)]
pub struct Source<'parts> {
    pub stores: &'parts Stores,
    pub segment: Segment,
    pub generation: i64,
    pub parts: &'parts [StagedPart],
    /// The text size after which the next part starts a new object: [`OBJECT_TEXT_BYTES`].
    pub object_bytes: usize,
}

impl<'parts> Source<'parts> {
    /// The objects, built from the parts read again from staging.
    pub fn objects(self) -> Objects<'parts> {
        Objects {
            source: self,
            next_part: 0,
            open: None,
        }
    }
}

/// The objects of a day, built one at a time.
pub struct Objects<'parts> {
    source: Source<'parts>,
    next_part: usize,
    /// The object being built, with its hour.
    open: Option<(u32, ArchiveObject)>,
}

impl Objects<'_> {
    /// The next object, or `None` after the last.
    pub async fn next(&mut self) -> Result<Option<ArchiveObject>, ArchiveError> {
        let Source {
            stores,
            segment,
            generation,
            parts,
            object_bytes,
        } = self.source;
        while let Some(part) = parts.get(self.next_part) {
            self.next_part += 1;
            let text = staging::text(stores, segment, part).await?;
            if let Some((hour, object)) = &mut self.open
                && *hour == part.hour
                && object.text.len() < object_bytes
            {
                object.text.push_str(&text);
                continue;
            }
            let name = format!(
                "days/{}/{}/{generation:020}/{:02}-{:020}.jsonl.zst",
                segment.shard, segment.day, part.hour, part.first_seq
            );
            let started = (part.hour, ArchiveObject { name, text });
            if let Some((_, done)) = self.open.replace(started) {
                return Ok(Some(done));
            }
        }
        Ok(self.open.take().map(|(_, object)| object))
    }
}

/// Seals and writes an object of `segment`. An object of that name must hold the same text.
pub async fn write_object(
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
pub async fn read_object(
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

/// Writes a manifest. A manifest of that name must be the same.
pub async fn write_manifest(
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

fn invalid(reason: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(reason.to_string())
}
