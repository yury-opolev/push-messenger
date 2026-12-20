//! Verification of archived days: every gap, reordering, change, insertion and deletion of a
//! record, and every broken link between manifests, is reported.
//!
//! Links between days cannot show that the last days were dropped or rebuilt. Only the expected
//! range and an anchor, the trusted hash of the last manifest, can prove that.

use std::collections::BTreeSet;

use crate::chain::{ChainedRecord, line_hash};
use crate::hash::Hash;
use crate::manifest::{Manifest, ManifestObject};
use crate::record::Day;
use crate::strict::parse_strict;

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
    fn of(problems: &[Problem], anchored: bool) -> Assurance {
        match (problems.is_empty(), anchored) {
            (false, _) => Assurance::Failed,
            (true, true) => Assurance::Complete,
            (true, false) => Assurance::ConsistentOnly,
        }
    }
}

/// The outcome of a verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verification {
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
    let manifest = &day.manifest;
    let mut walk = Walk::new(manifest);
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

/// The state of a walk along the chain of one segment.
struct Walk {
    day: Day,
    shard: u32,
    records: u64,
    expected_seq: u64,
    first_hash: Option<Hash>,
    last_hash: Hash,
    problems: Vec<Problem>,
}

impl Walk {
    fn new(manifest: &Manifest) -> Walk {
        Walk {
            day: manifest.day,
            shard: manifest.shard,
            records: 0,
            expected_seq: 1,
            first_hash: None,
            last_hash: manifest.previous,
            problems: Vec::new(),
        }
    }

    fn read_object(&mut self, object: &ArchiveObject) {
        for (index, line) in object.text.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            self.records += 1;
            match read_line(line) {
                Ok((record, computed)) => self.step(&record, computed),
                Err(reason) => self.problems.push(Problem::Unreadable {
                    object: object.name.clone(),
                    line: index + 1,
                    reason,
                }),
            }
        }
    }

    fn step(&mut self, record: &ChainedRecord, computed: Hash) {
        let seq = record.seq;
        if (record.day, record.shard) != (self.day, self.shard) {
            self.problems.push(Problem::WrongSegment { seq });
        }
        self.check_order(seq);
        if record.prev_hash != self.last_hash {
            self.problems.push(Problem::BrokenLink { seq });
        }
        if computed != record.hash {
            self.problems.push(Problem::Modified { seq });
        }
        self.first_hash.get_or_insert(record.hash);
        self.last_hash = record.hash;
    }

    fn check_order(&mut self, seq: u64) {
        if seq > self.expected_seq {
            self.problems.push(Problem::Gap {
                expected: self.expected_seq,
                found: seq,
            });
        } else if seq < self.expected_seq {
            self.problems.push(Problem::OutOfOrder {
                expected: self.expected_seq,
                found: seq,
            });
        }
        match seq.checked_add(1) {
            Some(after) => self.expected_seq = self.expected_seq.max(after),
            None => self.problems.push(Problem::SequenceOverflow { seq }),
        }
    }

    fn finish(mut self, manifest: &Manifest) -> Verification {
        if self.records != manifest.records {
            self.problems.push(Problem::RecordCount {
                listed: manifest.records,
                found: self.records,
            });
        }
        if self.first_hash != manifest.first_hash {
            self.problems.push(Problem::FirstHash);
        }
        if self.first_hash.map(|_| self.last_hash) != manifest.last_hash {
            self.problems.push(Problem::LastHash);
        }
        Verification {
            records: self.records,
            assurance: Assurance::of(&self.problems, false),
            problems: self.problems,
            next_genesis: manifest.hash(),
        }
    }
}

/// Reads a record line and computes the hash it should have.
fn read_line(line: &str) -> Result<(ChainedRecord, Hash), String> {
    let mut value = parse_strict(line).map_err(|error| error.to_string())?;
    let record: ChainedRecord =
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    if let Some(map) = value.as_object_mut() {
        map.remove("hash");
    }
    let computed = line_hash(record.prev_hash, &value).map_err(|error| error.to_string())?;
    Ok((record, computed))
}
