//! What an export tells about each day: where its records came from and what was not found.

use push_audit::Hash;
use push_audit::record::Day;
use serde::Serialize;

use super::plan::GapReason;

/// A note on a day that is not a failure.
pub const HOT_MISMATCH: &str = "hot_mismatch";
pub const HOT_FAILED_VERIFICATION: &str = "hot_failed_verification";
pub const HOT_UNAVAILABLE: &str = "hot_unavailable";

/// The report of one day of an export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DayReport {
    pub day: Day,
    /// `hot`, `archive`, `open` or `gap`.
    pub source: &'static str,
    /// The records of the day that the filters selected.
    pub records: u64,
    /// Why the day gave nothing: `before_chain`, `not_finalized`, `expired` or `unverified`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<&'static str>,
    /// What was wrong with a day that did not verify.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<&'static str>,
    /// The records of the day that a withheld stub stands for, because their retention is over.
    #[serde(skip_serializing_if = "is_zero")]
    pub withheld: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl DayReport {
    /// A day that gave `records` lines from `source`.
    pub fn found(day: Day, source: &'static str, records: usize) -> DayReport {
        DayReport {
            day,
            source,
            records: u64::try_from(records).unwrap_or(u64::MAX),
            gap: None,
            problems: None,
            notes: Vec::new(),
            withheld: 0,
        }
    }

    /// A day that gave nothing, for `reason`.
    pub fn gap(day: Day, reason: &GapReason) -> DayReport {
        let (gap, problems) = match reason {
            GapReason::BeforeChain => ("before_chain", None),
            GapReason::NotFinalized => ("not_finalized", None),
            GapReason::Unverified { problems } => ("unverified", Some(problems.clone())),
            GapReason::Expired => ("expired", None),
            GapReason::Rehydrating => ("rehydrating", None),
        };
        DayReport {
            gap: Some(gap),
            problems,
            ..DayReport::found(day, "gap", 0)
        }
    }

    pub fn with_notes(self, notes: Vec<&'static str>) -> DayReport {
        DayReport { notes, ..self }
    }

    /// Whether the day gave all that it holds. A day before the chain started holds nothing, so
    /// it is not missing anything. A day whose retention is over is gone by design.
    pub fn is_complete(&self) -> bool {
        match (self.source, self.gap) {
            ("open", _) => false,
            (_, Some("before_chain" | "expired") | None) => true,
            _ => false,
        }
    }
}

/// The trusted end of the chain at the time of the export: the latest manifest of the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Anchor {
    pub day: Day,
    pub manifest: Hash,
}

/// The report of a whole export, written into the package as `report.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    pub days: Vec<DayReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
    /// A filter on a person sees conversation members only from member lists inside the range.
    pub member_seed: &'static str,
    pub complete: bool,
}

impl ExportReport {
    pub fn new(days: Vec<DayReport>, anchor: Option<Anchor>) -> ExportReport {
        let complete = days.iter().all(DayReport::is_complete);
        ExportReport {
            days,
            anchor,
            member_seed: "none",
            complete,
        }
    }

    pub fn records(&self) -> u64 {
        self.days.iter().map(|day| day.records).sum()
    }
}
