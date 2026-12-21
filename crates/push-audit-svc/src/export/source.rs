//! Reading the lines of one day for an export, from the hot store or the archive.
//!
//! A day from the hot store is read whole and checked against the archive's manifest, which
//! the ledger vouches for: line count, first and last hash, every link and every record hash.
//! A day that fails the check, or that the hot store cannot give, is read from the archive and
//! noted. A day that neither store can give is a gap in the report, not an error. The records
//! of a day go through one [`Matcher`] for the whole range, so the member lists of one day
//! still count on the next. A day that fails leaves the matcher as it was.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use push_audit::record::Day;
use push_audit::{Manifest, decode_line, verify_lines};

use super::ExportError;
use super::plan::{DayPlan, GapReason, Source};
use super::rehydrating::ensure_online;
use super::report::{DayReport, HOT_FAILED_VERIFICATION, HOT_MISMATCH, HOT_UNAVAILABLE};
use crate::archive::finalize::recorded_manifest;
use crate::archive::ledger::{FinalizedDay, Ledger};
use crate::archive::{ArchiveError, Stores};
use crate::hot::HotReader;
use crate::hot::archive_query::scan_day;
use crate::hot::query::Matcher;

/// The selected lines of one day, and what to report about it.
pub struct DayOutcome {
    pub lines: Vec<String>,
    pub report: DayReport,
    /// The official manifest of a finalized day, for the package.
    pub manifest: Option<Manifest>,
}

#[async_trait]
pub trait DaySource: Send {
    /// The lines of the planned day that `matcher` selects.
    async fn day(
        &mut self,
        plan: &DayPlan,
        matcher: &mut Matcher,
    ) -> Result<DayOutcome, ExportError>;
}

/// Reads days from the hot store when the plan says so, and from the archive otherwise.
pub struct Combined {
    reader: Reader,
    ledger: Box<dyn Ledger>,
    /// The days whose retention is over: their objects may be gone.
    expired: BTreeSet<Day>,
}

/// The stores that a day is read from.
struct Reader {
    stores: Stores,
    hot: Arc<dyn HotReader>,
    shard: u32,
}

impl Combined {
    pub fn new(
        stores: Stores,
        ledger: Box<dyn Ledger>,
        hot: Arc<dyn HotReader>,
        shard: u32,
    ) -> Combined {
        Combined {
            reader: Reader { stores, hot, shard },
            ledger,
            expired: BTreeSet::new(),
        }
    }

    /// Reports a day of `expired` that cannot be read as expired, not as unverified.
    pub fn with_expired(self, expired: BTreeSet<Day>) -> Combined {
        Combined { expired, ..self }
    }
}

#[async_trait]
impl DaySource for Combined {
    async fn day(
        &mut self,
        plan: &DayPlan,
        matcher: &mut Matcher,
    ) -> Result<DayOutcome, ExportError> {
        let mut notes = Vec::new();
        if plan.hot_mismatch {
            notes.push(HOT_MISMATCH);
        }
        match &plan.source {
            Source::Gap(reason) => Ok(gap(plan.day, reason, notes)),
            Source::OpenDay => Ok(self.reader.open_day(plan.day, matcher).await),
            Source::Archive { .. } => self.archive_day(plan.day, matcher, notes).await,
            Source::Hot { .. } => self.hot_day(plan.day, matcher, notes).await,
        }
    }
}

impl Combined {
    async fn hot_day(
        &mut self,
        day: Day,
        matcher: &mut Matcher,
        mut notes: Vec<&'static str>,
    ) -> Result<DayOutcome, ExportError> {
        let Some(recorded) = self.ledger.finalized_day(self.reader.shard, day).await? else {
            return Ok(gap(day, &GapReason::NotFinalized, notes));
        };
        if let Some((lines, manifest)) = self.reader.verified_hot(&recorded, matcher).await {
            let report = DayReport::found(day, "hot", lines.len()).with_notes(notes);
            return Ok(DayOutcome {
                lines,
                report,
                manifest: Some(manifest),
            });
        }
        notes.push(HOT_FAILED_VERIFICATION);
        self.archive_day(day, matcher, notes).await
    }

    async fn archive_day(
        &mut self,
        day: Day,
        matcher: &mut Matcher,
        notes: Vec<&'static str>,
    ) -> Result<DayOutcome, ExportError> {
        let Some(recorded) = self.ledger.finalized_day(self.reader.shard, day).await? else {
            return Ok(gap(day, &GapReason::NotFinalized, notes));
        };
        Ok(match self.reader.read_archive(&recorded, matcher).await {
            Ok((lines, manifest)) => DayOutcome {
                report: DayReport::found(day, "archive", lines.len()).with_notes(notes),
                lines,
                manifest: Some(manifest),
            },
            // Only an object that is gone is expected. A changed one is still a problem.
            Err(ArchiveError::Missing(_)) if self.expired.contains(&day) => {
                gap(day, &GapReason::Expired, notes)
            }
            Err(ArchiveError::Rehydrating(_)) => gap(day, &GapReason::Rehydrating, notes),
            Err(error) => {
                let problems = error.to_string();
                gap(day, &GapReason::Unverified { problems }, notes)
            }
        })
    }
}

impl Reader {
    /// What the hot store holds of a day that is still open. Nothing vouches for it.
    async fn open_day(&self, day: Day, matcher: &mut Matcher) -> DayOutcome {
        let selected = match self.hot.day_lines(day, self.shard).await {
            Ok(lines) => select(&lines, matcher),
            Err(_) => None,
        };
        let report = match &selected {
            Some(lines) => DayReport::found(day, "open", lines.len()),
            None => DayReport::found(day, "open", 0).with_notes(vec![HOT_UNAVAILABLE]),
        };
        DayOutcome {
            lines: selected.unwrap_or_default(),
            report,
            manifest: None,
        }
    }

    /// The selected lines of a day of the hot store that matches the ledger's manifest.
    async fn verified_hot(
        &self,
        recorded: &FinalizedDay,
        matcher: &mut Matcher,
    ) -> Option<(Vec<String>, Manifest)> {
        let manifest = recorded_manifest(&self.stores, recorded).await.ok()?;
        let lines = self.hot.day_lines(recorded.day, self.shard).await.ok()?;
        if !verify_lines(&manifest, &lines).problems.is_empty() {
            return None;
        }
        select(&lines, matcher).map(|selected| (selected, manifest))
    }

    async fn read_archive(
        &self,
        recorded: &FinalizedDay,
        matcher: &mut Matcher,
    ) -> Result<(Vec<String>, Manifest), ArchiveError> {
        let manifest = recorded_manifest(&self.stores, recorded).await?;
        ensure_online(&self.stores.locked, &manifest).await?;
        let mut trial = matcher.clone();
        let mut lines = Vec::new();
        scan_day(&self.stores, recorded, &mut trial, &mut lines).await?;
        *matcher = trial;
        Ok((lines, manifest))
    }
}

fn gap(day: Day, reason: &GapReason, notes: Vec<&'static str>) -> DayOutcome {
    DayOutcome {
        lines: Vec::new(),
        report: DayReport::gap(day, reason).with_notes(notes),
        manifest: None,
    }
}

/// The lines that `matcher` selects, or `None` when a line cannot be read. The matcher moves
/// on only when every line was read.
fn select(lines: &[String], matcher: &mut Matcher) -> Option<Vec<String>> {
    let mut trial = matcher.clone();
    let mut selected = Vec::new();
    for line in lines {
        let chained = decode_line(line).ok()?;
        if trial.accept(&chained) {
            selected.push(line.clone());
        }
    }
    *matcher = trial;
    Some(selected)
}
