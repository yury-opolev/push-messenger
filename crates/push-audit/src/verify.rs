//! Verification of archived days: every gap, reordering, change, insertion and deletion of a
//! record, and every broken link between manifests, is reported.
//!
//! Links between days cannot show that the last days were dropped or rebuilt. Only the expected
//! range and an anchor, the trusted hash of the last manifest, can prove that.

use std::collections::BTreeSet;

use crate::hash::Hash;
use crate::manifest::{Manifest, ManifestObject};
use crate::record::Day;
use crate::stream::Walk;

/// An archive object as read back: its name and its JSON lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveObject {
    pub name: String,
    pub text: String,
}

/// One finalized day of one shard: its manifest and the objects found for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveDay {
    pub manifest: Manifest,
    pub objects: Vec<ArchiveObject>,
}

/// Something that shows the archive is not as it was written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("object {name} is listed in the manifest but missing")]
    ObjectMissing { name: String },
    #[error("object {name} is not listed in the manifest")]
    ObjectUnlisted { name: String },
    #[error("object {name} is listed more than once in the manifest")]
    DuplicateListed { name: String },
    #[error("object {name} was found more than once")]
    DuplicateObject { name: String },
    #[error("object {name} differs from its manifest entry")]
    ObjectChanged { name: String },
    #[error("line {line} of object {object} cannot be read: {reason}")]
    Unreadable {
        object: String,
        line: usize,
        reason: String,
    },
    #[error("record {seq} belongs to another day or shard")]
    WrongSegment { seq: u64 },
    #[error("records {expected} to {} are missing", found - 1)]
    Gap { expected: u64, found: u64 },
    #[error("record {found} comes where record {expected} or later was expected")]
    OutOfOrder { expected: u64, found: u64 },
    #[error("record {seq} has the last sequence number there can be")]
    SequenceOverflow { seq: u64 },
    #[error("record {seq} does not link to the record before it")]
    BrokenLink { seq: u64 },
    #[error("record {seq} was changed after it was chained")]
    Modified { seq: u64 },
    #[error("record {seq} is a withheld stub, which an archive never holds")]
    WithheldNotAllowed { seq: u64 },
    #[error("the manifest lists {listed} records, but {found} were found")]
    RecordCount { listed: u64, found: u64 },
    #[error("the first record differs from the manifest")]
    FirstHash,
    #[error("the last record differs from the manifest")]
    LastHash,
    #[error("the manifest of {day} does not link to the manifest before it")]
    ManifestLink { day: Day, expected: Hash },
    #[error("the manifests of {from} to {to} are missing")]
    MissingDays { from: Day, to: Day },
    #[error("the manifest of {day} is repeated or outside the range")]
    UnexpectedDay { day: Day },
    #[error("the manifest of {day} belongs to shard {shard}")]
    WrongShard { day: Day, shard: u32 },
    #[error("the last manifest does not match the trusted anchor")]
    AnchorMismatch { expected: Hash },
    #[error("the range from {from} to {to} runs backwards")]
    ReversedRange { from: Day, to: Day },
}

/// What a verification proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assurance {
    /// No problems, and the last manifest matches the trusted anchor. No day was dropped or
    /// rebuilt.
    Complete,
    /// No problems, but there was no anchor. Dropped or rebuilt last days cannot be ruled out.
    ConsistentOnly,
    /// At least one problem was found.
    Failed,
}

impl Assurance {
    pub(crate) fn of(problems: &[Problem], anchored: bool) -> Assurance {
        match (problems.is_empty(), anchored) {
            (false, _) => Assurance::Failed,
            (true, true) => Assurance::Complete,
            (true, false) => Assurance::ConsistentOnly,
        }
    }
}

/// A record of an export that a stub stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithheldLine {
    pub seq: u64,
    pub reason: String,
}

/// The outcome of a verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verification {
    /// The stubs that an export verification took as links. Empty for an archive.
    pub withheld: Vec<WithheldLine>,
    pub records: u64,
    pub problems: Vec<Problem>,
    /// The hash of the last manifest: the genesis that the next day must link to.
    pub next_genesis: Hash,
    pub assurance: Assurance,
}

/// What the archive must hold: every day from `from_day` to `to_day` of one shard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedRange {
    pub shard: u32,
    pub from_day: Day,
    pub to_day: Day,
    /// What the manifest of `from_day` links to: the hash of the manifest before it, or
    /// [`Hash::ZERO`] for the first day of the shard.
    pub genesis: Hash,
    /// The hash of the manifest of `to_day`, from a source the archive cannot change.
    pub anchor: Option<Hash>,
}

/// Verifies the days of one shard against the range they must cover, in order.
pub fn verify_days(range: &ExpectedRange, days: &[ArchiveDay]) -> Verification {
    if range.from_day > range.to_day {
        let problems = vec![Problem::ReversedRange {
            from: range.from_day,
            to: range.to_day,
        }];
        return Verification {
            records: 0,
            problems,
            next_genesis: range.genesis,
            assurance: Assurance::Failed,
            withheld: Vec::new(),
        };
    }
    let mut walk = RangeWalk::new(range);
    for day in days {
        walk.visit(day);
    }
    walk.finish()
}

/// The state of a walk along the days of a range.
struct RangeWalk<'range> {
    range: &'range ExpectedRange,
    /// The day the next manifest should be for, or `None` past the last day there can be.
    next_day: Option<Day>,
    total: Verification,
}

impl RangeWalk<'_> {
    fn new(range: &ExpectedRange) -> RangeWalk<'_> {
        RangeWalk {
            range,
            next_day: Some(range.from_day),
            total: Verification {
                records: 0,
                problems: Vec::new(),
                next_genesis: range.genesis,
                assurance: Assurance::Failed,
                withheld: Vec::new(),
            },
        }
    }

    fn visit(&mut self, day: &ArchiveDay) {
        let date = day.manifest.day;
        let in_range = |next: &Day| *next <= date && date <= self.range.to_day;
        let Some(next) = self.next_day.filter(in_range) else {
            self.total
                .problems
                .push(Problem::UnexpectedDay { day: date });
            return;
        };
        if next < date {
            let to = date.previous().unwrap_or(next);
            self.total
                .problems
                .push(Problem::MissingDays { from: next, to });
        }
        if day.manifest.shard != self.range.shard {
            self.total.problems.push(Problem::WrongShard {
                day: date,
                shard: day.manifest.shard,
            });
        }
        let verification = verify_day(self.total.next_genesis, day);
        self.total.records += verification.records;
        self.total.problems.extend(verification.problems);
        self.total.next_genesis = verification.next_genesis;
        self.next_day = date.next();
    }

    fn finish(mut self) -> Verification {
        let to_day = self.range.to_day;
        if let Some(from) = self.next_day.filter(|next| *next <= to_day) {
            self.total
                .problems
                .push(Problem::MissingDays { from, to: to_day });
        }
        let anchor = self.range.anchor;
        if let Some(expected) = anchor.filter(|anchor| *anchor != self.total.next_genesis) {
            self.total
                .problems
                .push(Problem::AnchorMismatch { expected });
        }
        self.total.assurance = Assurance::of(&self.total.problems, anchor.is_some());
        self.total
    }
}

/// Verifies one day of one shard. `genesis` is the hash of the manifest before it.
///
/// This proves only that the day is consistent. Use [`verify_days`] to prove a range complete.
pub fn verify_day(genesis: Hash, day: &ArchiveDay) -> Verification {
    verify_day_with(genesis, day, Walk::new)
}

/// Verifies one day of an export, which may hold withheld stubs in place of expired records.
/// The stubs are linked and listed, but their content is not proven.
pub fn verify_export_day(genesis: Hash, day: &ArchiveDay) -> Verification {
    verify_day_with(genesis, day, |day, shard, previous| {
        Walk::new(day, shard, previous).allowing_withheld()
    })
}

fn verify_day_with(
    genesis: Hash,
    day: &ArchiveDay,
    start: impl FnOnce(Day, u32, Hash) -> Walk,
) -> Verification {
    let manifest = &day.manifest;
    let mut walk = start(manifest.day, manifest.shard, manifest.previous);
    if manifest.previous != genesis {
        walk.problems.push(Problem::ManifestLink {
            day: manifest.day,
            expected: genesis,
        });
    }
    check_objects(day, &mut walk.problems);
    for listed in &manifest.objects {
        if let Some(object) = day.objects.iter().find(|object| object.name == listed.name) {
            walk.read_object(object);
        }
    }
    walk.finish(manifest)
}

/// Verifies the lines of one day as read from another store, such as the hot store, against the
/// manifest of that day. The chain starts at the manifest's own `previous` hash, so this proves
/// the lines are the day the manifest describes, not that the manifest is the archive's.
pub fn verify_lines<L: AsRef<str>>(
    manifest: &Manifest,
    lines: impl IntoIterator<Item = L>,
) -> Verification {
    let mut walk = Walk::new(manifest.day, manifest.shard, manifest.previous);
    walk.read_lines("lines", lines);
    walk.finish(manifest)
}

/// Verifies the lines of a day of an export, which may hold withheld stubs. The stubs are
/// linked and listed in [`Verification::withheld`].
pub fn verify_export_lines<L: AsRef<str>>(
    manifest: &Manifest,
    lines: impl IntoIterator<Item = L>,
) -> Verification {
    let mut walk = Walk::new(manifest.day, manifest.shard, manifest.previous).allowing_withheld();
    walk.read_lines("lines", lines);
    walk.finish(manifest)
}

/// The names that appear more than once, each named once.
fn repeated<'name>(names: impl Iterator<Item = &'name str>) -> BTreeSet<&'name str> {
    let mut seen = BTreeSet::new();
    names.filter(|name| !seen.insert(*name)).collect()
}

fn check_objects(day: &ArchiveDay, problems: &mut Vec<Problem>) {
    let listed_names = day
        .manifest
        .objects
        .iter()
        .map(|object| object.name.as_str());
    for name in repeated(listed_names) {
        problems.push(Problem::DuplicateListed {
            name: name.to_string(),
        });
    }
    for name in repeated(day.objects.iter().map(|object| object.name.as_str())) {
        problems.push(Problem::DuplicateObject {
            name: name.to_string(),
        });
    }
    for listed in &day.manifest.objects {
        let found = day.objects.iter().find(|object| object.name == listed.name);
        match found {
            None => problems.push(Problem::ObjectMissing {
                name: listed.name.clone(),
            }),
            Some(object) if ManifestObject::describe(&object.name, &object.text) != *listed => {
                problems.push(Problem::ObjectChanged {
                    name: listed.name.clone(),
                });
            }
            Some(_) => {}
        }
    }
    let listed = |name: &str| {
        day.manifest
            .objects
            .iter()
            .any(|object| object.name == name)
    };
    for object in day.objects.iter().filter(|object| !listed(&object.name)) {
        problems.push(Problem::ObjectUnlisted {
            name: object.name.clone(),
        });
    }
}
