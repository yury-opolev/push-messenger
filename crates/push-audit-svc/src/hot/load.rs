//! Loading a finalized day from the archive into the hot store.
//!
//! The day is read back and verified against the ledger's manifest first. Then its objects
//! are read one at a time and each must be the one the manifest describes before its lines
//! go in. The marker comes last, so a marker means the whole day was loaded. A day that was
//! dropped has no marker and loads again the same way: this is also the rebuild.

use push_audit::record::Timestamp;
use push_audit::{ArchiveObject, ManifestObject, Segment};

use super::{Hot, HotError, HotLine, LoadedDay};
use crate::archive::finalize::official;
use crate::archive::ledger::FinalizedDay;
use crate::archive::objects::read_object;
use crate::archive::{ArchiveError, Stores};

/// Loads the day and marks it. Returns how many records it holds. The day is emptied first,
/// so a line that is not in the archive, such as one a fenced drainer fed late, cannot stay.
/// One loader holds the day from the reset to the marker. When another one holds it, this
/// returns `None` and changes nothing.
pub async fn load_day(
    stores: &Stores,
    recorded: &FinalizedDay,
    hot: &Hot,
) -> Result<Option<u64>, HotError> {
    load_until(stores, recorded, hot, None).await
}

/// Loads the day like [`load_day`], and marks it as a loan that the keeper drops at `until`.
pub async fn load_until(
    stores: &Stores,
    recorded: &FinalizedDay,
    hot: &Hot,
    until: Option<Timestamp>,
) -> Result<Option<u64>, HotError> {
    let maintenance = hot.maintenance();
    let Some(_lock) = maintenance.try_lock_day(recorded.day).await? else {
        return Ok(None);
    };
    let manifest = official(stores, recorded).await?;
    let segment = Segment {
        day: recorded.day,
        shard: recorded.shard,
    };
    maintenance.reset_day(recorded.day).await?;
    let writer = hot.writer();
    let mut records = 0;
    for listed in &manifest.objects {
        let object = read_object(stores, segment, &listed.name).await?;
        if ManifestObject::describe(&object.name, &object.text) != *listed {
            return Err(ArchiveError::Differs(object.name).into());
        }
        let lines = object_lines(&object)?;
        writer.insert(&lines).await?;
        records += lines.len() as u64;
    }
    let loaded = LoadedDay {
        day: recorded.day,
        shard: recorded.shard,
        manifest: recorded.manifest,
        records,
        rehydrated_until: until,
    };
    writer.mark_loaded(&loaded).await?;
    Ok(Some(records))
}

/// The lines of an object, each with its place in it.
fn object_lines(object: &ArchiveObject) -> Result<Vec<HotLine>, HotError> {
    let place = |index: usize| {
        u32::try_from(index)
            .map_err(|_| HotError::Unreadable("an object has too many lines".into()))
    };
    object
        .text
        .lines()
        .enumerate()
        .map(|(index, text)| Ok(HotLine::parse(text)?.within(&object.name, place(index)?)))
        .collect()
}
