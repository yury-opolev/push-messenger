//! The months whose data keys stay because an archive object is under a legal hold: without the
//! keys nobody could read what the hold keeps.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use super::RetentionError;
use super::hold::held_days;
use crate::erasure::Month;
use crate::sink::TrailStore;

/// How long a list of the holds counts. Anybody may hold a version at any time.
const FRESH: Duration = Duration::from_secs(60);

/// Tells which months are held, from a list of the archive that is at most a minute old.
pub struct HeldMonths<'a> {
    archive: &'a TrailStore,
    held: Option<(Instant, BTreeSet<Month>)>,
    failed: Option<String>,
}

impl<'a> HeldMonths<'a> {
    pub fn new(archive: &'a TrailStore) -> HeldMonths<'a> {
        HeldMonths {
            archive,
            held: None,
            failed: None,
        }
    }

    /// Those of `months` that are held, or `None` when the archive did not list its holds. Then it
    /// is not asked again, because each account of the pass would wait for the same failure.
    pub async fn known(&mut self, months: &[Month]) -> Option<BTreeSet<Month>> {
        if self.failed.is_some() {
            return None;
        }
        match self.of(months).await {
            Ok(held) => Some(held),
            Err(error) => {
                self.failed = Some(error.to_string());
                None
            }
        }
    }

    /// Why the holds are not known.
    pub fn into_failure(self) -> Option<String> {
        self.failed
    }

    /// Those of `months` that are held.
    pub async fn of(&mut self, months: &[Month]) -> Result<BTreeSet<Month>, RetentionError> {
        let Some(holder) = self.archive.holder().filter(|_| !months.is_empty()) else {
            return Ok(BTreeSet::new());
        };
        let held = match self.held.take() {
            Some((at, held)) if at.elapsed() < FRESH => (at, held),
            _ => {
                let days = held_days(holder.as_ref()).await?;
                (
                    Instant::now(),
                    days.into_iter().flat_map(months_in).collect(),
                )
            }
        };
        let (_, held) = self.held.insert(held);
        Ok(months
            .iter()
            .filter(|month| held.contains(month))
            .copied()
            .collect())
    }
}

/// The months whose records can be in an archive object of `day`. A record is sealed with the key
/// of the month in which it happened, and it is archived when it is drained, which can be in the
/// next month.
fn months_in(day: push_audit::record::Day) -> impl Iterator<Item = Month> {
    let month = Month::of(day);
    let before = month.first_day().pred_opt().map(Month::from_column);
    before.into_iter().chain([month])
}

#[cfg(test)]
mod tests;
