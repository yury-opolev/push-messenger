//! Lines that were too big for an entity are kept as a reference to their place in the
//! archive. This reads them back from there and checks each against the hash stored with the
//! reference, so a changed archive object never passes for a hot line.

use std::collections::HashMap;

use push_audit::Segment;

use super::layout::{parse_day, parse_row};
use super::store::Entity;
use super::write::digest;
use crate::archive::Stores;
use crate::archive::objects::read_object;
use crate::hot::HotError;

/// Reads the text of entities, and each archive object once.
pub(super) struct Resolver<'stores> {
    stores: &'stores Stores,
    objects: HashMap<String, Vec<String>>,
}

fn unreadable(reason: &str) -> HotError {
    HotError::Unreadable(format!("a hot line cannot be resolved: {reason}"))
}

impl<'stores> Resolver<'stores> {
    pub(super) fn new(stores: &'stores Stores) -> Resolver<'stores> {
        Resolver {
            stores,
            objects: HashMap::new(),
        }
    }

    /// The line of an entity: stored in it, or read from the archive.
    pub(super) async fn text(&mut self, entity: &Entity) -> Result<String, HotError> {
        if let Some(line) = entity.text("Line") {
            return Ok(line.to_string());
        }
        let place = entity.text("Ref").and_then(|place| place.split_once('\n'));
        let (object, index) = place.ok_or_else(|| unreadable("it has no line and no reference"))?;
        let index: usize = index
            .parse()
            .map_err(|_| unreadable("the reference has no number"))?;
        let day = entity.partition.get(..8).and_then(parse_day);
        let shard = parse_row(&entity.row).map(|(shard, _)| shard);
        let segment = day.zip(shard).map(|(day, shard)| Segment { day, shard });
        let segment = segment.ok_or_else(|| unreadable("its keys name no day"))?;
        if !self.objects.contains_key(object) {
            let read = read_object(self.stores, segment, object).await?;
            let lines = read.text.lines().map(str::to_string).collect();
            self.objects.insert(object.to_string(), lines);
        }
        let line = self.objects[object]
            .get(index)
            .ok_or_else(|| unreadable("the object is shorter"))?;
        match Some(digest(line).as_str()) == entity.text("Sha") {
            true => Ok(line.clone()),
            false => Err(unreadable(
                "the archive's line differs from the one that was stored",
            )),
        }
    }
}
