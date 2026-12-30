//! The months whose archive objects are under a legal hold. Their data keys stay: without them
//! nobody could read what the hold keeps.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::future::try_join_all;
use push_audit::record::Day;

use super::RetentionError;
use super::hold::{by_day, versions};
use super::holds::{HoldBook, VersionKey};
use crate::erasure::Month;
use crate::sink::bucket::ObjectVersion;
use crate::sink::{LegalHold, TrailStore};

/// How many versions are asked for their hold at once.
const AT_ONCE: usize = 16;

type Days = BTreeMap<Day, Vec<ObjectVersion>>;

/// Tells which months are held, and remembers the answers for one pass.
///
/// Anybody may hold a version at any time, so a month is looked at right before its keys would
/// go. That happens once for a month without a hold, because then its keys are gone.
pub struct HeldMonths<'a> {
    book: &'a mut dyn HoldBook,
    archive: &'a TrailStore,
    listed: Option<Days>,
    found: BTreeMap<Month, bool>,
}

impl<'a> HeldMonths<'a> {
    pub fn new(book: &'a mut dyn HoldBook, archive: &'a TrailStore) -> HeldMonths<'a> {
        HeldMonths {
            book,
            archive,
            listed: None,
            found: BTreeMap::new(),
        }
    }

    /// Those of `months` that are held.
    pub async fn of(&mut self, months: &[Month]) -> Result<BTreeSet<Month>, RetentionError> {
        let mut held = BTreeSet::new();
        for month in months {
            if self.is_held(*month).await? {
                held.insert(*month);
            }
        }
        Ok(held)
    }

    async fn is_held(&mut self, month: Month) -> Result<bool, RetentionError> {
        if let Some(found) = self.found.get(&month) {
            return Ok(*found);
        }
        let (from, to) = (Day(month.first_day()), month.last_day());
        let is_held = self.book.holds_within(from, to).await? || self.look(from, to).await?;
        self.found.insert(month, is_held);
        Ok(is_held)
    }

    /// Asks the archive about each object of the days, until one is held.
    async fn look(&mut self, from: Day, to: Day) -> Result<bool, RetentionError> {
        let Some(holder) = self.archive.holder().cloned() else {
            return Ok(false);
        };
        if self.listed.is_none() {
            self.listed = Some(by_day(versions(self.archive).await?, None));
        }
        let listed = self.listed.iter().flatten();
        for (day, versions) in listed.filter(|(day, _)| (from..=to).contains(*day)) {
            if let Some(key) = first_held(holder.as_ref(), versions).await? {
                self.book.note(&key, *day, false).await?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

async fn first_held(
    holder: &dyn LegalHold,
    versions: &[ObjectVersion],
) -> Result<Option<VersionKey>, RetentionError> {
    for versions in versions.chunks(AT_ONCE) {
        let asked: Vec<_> = versions
            .iter()
            .map(|version| holder.held(&version.name, &version.version))
            .collect();
        let held = try_join_all(asked).await?;
        if let Some((version, _)) = versions.iter().zip(held).find(|(_, held)| *held) {
            return Ok(Some((version.name.clone(), version.version.clone())));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
