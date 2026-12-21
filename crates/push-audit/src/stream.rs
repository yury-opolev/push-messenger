//! Verifying a day object by object, so that no reader holds a whole day in memory.
//!
//! [`ChainCheck`] walks the chain of a day as its objects are built, before a manifest
//! exists. [`DayCheck`] checks a finalized day against its manifest, one object at a time, in
//! the manifest's order. Both find what [`crate::verify_day`] finds.

use std::collections::BTreeSet;

use crate::chain::{ChainedRecord, Segment, line_hash};
use crate::hash::Hash;
use crate::manifest::{Manifest, ManifestObject};
use crate::record::Day;
use crate::strict::{exact, parse_strict};
use crate::verify::{ArchiveObject, Assurance, Problem, Verification, WithheldLine};
use crate::withheld::Withheld;

/// The chain of one day, walked object by object as the objects are built.
pub struct ChainCheck {
    walk: Walk,
}

impl ChainCheck {
    /// A walk of the chain of `segment` that links to `genesis`.
    pub fn new(segment: Segment, genesis: Hash) -> ChainCheck {
        ChainCheck {
            walk: Walk::new(segment.day, segment.shard, genesis),
        }
    }

    /// Walks the lines of the next object of the day.
    pub fn object(&mut self, object: &ArchiveObject) {
        self.walk.read_object(object);
    }

    /// The records walked so far.
    pub fn records(&self) -> u64 {
        self.walk.records
    }

    /// The hash of the first record, if there was one.
    pub fn first_hash(&self) -> Option<Hash> {
        self.walk.first_hash
    }

    /// The hash of the last record, if there was one.
    pub fn last_hash(&self) -> Option<Hash> {
        self.walk.first_hash.map(|_| self.walk.last_hash)
    }

    /// What the walk found wrong so far.
    pub fn problems(&self) -> &[Problem] {
        &self.walk.problems
    }
}

/// A finalized day, checked against its manifest one object at a time.
pub struct DayCheck {
    manifest: Manifest,
    walk: Walk,
    /// How many of the listed objects were checked.
    checked: usize,
}

impl DayCheck {
    /// Starts the check of the day of `manifest`, whose previous day's manifest has the hash
    /// `genesis`.
    pub fn new(genesis: Hash, manifest: Manifest) -> DayCheck {
        let mut walk = Walk::new(manifest.day, manifest.shard, manifest.previous);
        if manifest.previous != genesis {
            walk.problems.push(Problem::ManifestLink {
                day: manifest.day,
                expected: genesis,
            });
        }
        let mut seen = BTreeSet::new();
        for listed in &manifest.objects {
            if !seen.insert(listed.name.as_str()) {
                walk.problems.push(Problem::DuplicateListed {
                    name: listed.name.clone(),
                });
            }
        }
        DayCheck {
            manifest,
            walk,
            checked: 0,
        }
    }

    /// The name of the object to check next, or `None` when every listed object was checked.
    pub fn next_name(&self) -> Option<&str> {
        let listed = self.manifest.objects.get(self.checked)?;
        Some(listed.name.as_str())
    }

    /// Checks the next object. An object under another name than [`DayCheck::next_name`] is
    /// not listed there.
    pub fn object(&mut self, object: &ArchiveObject) {
        let Some(listed) = self.manifest.objects.get(self.checked) else {
            return self.unlisted(object);
        };
        if listed.name != object.name {
            return self.unlisted(object);
        }
        if ManifestObject::describe(&object.name, &object.text) != *listed {
            self.walk.problems.push(Problem::ObjectChanged {
                name: listed.name.clone(),
            });
        }
        self.checked += 1;
        self.walk.read_object(object);
    }

    fn unlisted(&mut self, object: &ArchiveObject) {
        self.walk.problems.push(Problem::ObjectUnlisted {
            name: object.name.clone(),
        });
    }

    /// The outcome. A listed object that was not checked is missing.
    pub fn finish(mut self) -> Verification {
        for listed in &self.manifest.objects[self.checked..] {
            self.walk.problems.push(Problem::ObjectMissing {
                name: listed.name.clone(),
            });
        }
        self.walk.finish(&self.manifest)
    }
}

/// The state of a walk along the chain of one segment.
pub(crate) struct Walk {
    day: Day,
    shard: u32,
    records: u64,
    expected_seq: u64,
    first_hash: Option<Hash>,
    last_hash: Hash,
    pub(crate) problems: Vec<Problem>,
    /// Whether a withheld stub is part of the chain, as in an export, or a problem.
    allow_withheld: bool,
    withheld: Vec<WithheldLine>,
}

impl Walk {
    /// A walk of the chain of `day` and `shard` that starts at `previous`.
    pub(crate) fn new(day: Day, shard: u32, previous: Hash) -> Walk {
        Walk {
            day,
            shard,
            records: 0,
            expected_seq: 1,
            first_hash: None,
            last_hash: previous,
            problems: Vec::new(),
            allow_withheld: false,
            withheld: Vec::new(),
        }
    }

    /// A walk that takes withheld stubs as links, and lists them.
    pub(crate) fn allowing_withheld(self) -> Walk {
        Walk {
            allow_withheld: true,
            ..self
        }
    }

    pub(crate) fn read_object(&mut self, object: &ArchiveObject) {
        self.read_lines(&object.name, object.text.lines());
    }

    /// Walks lines that came from `source`, which names them in what it reports.
    pub(crate) fn read_lines<L: AsRef<str>>(
        &mut self,
        source: &str,
        lines: impl IntoIterator<Item = L>,
    ) {
        for (index, line) in lines.into_iter().enumerate() {
            let line = line.as_ref();
            if line.is_empty() {
                continue;
            }
            self.records += 1;
            match read_line(line) {
                Ok(Line::Record(record, computed)) => {
                    self.step(&Place::of(&record), computed != record.hash);
                }
                Ok(Line::Withheld(stub)) => self.withheld_line(&stub),
                Err(reason) => self.problems.push(Problem::Unreadable {
                    object: source.to_string(),
                    line: index + 1,
                    reason,
                }),
            }
        }
    }

    fn withheld_line(&mut self, stub: &Withheld) {
        if self.allow_withheld {
            self.withheld.push(WithheldLine {
                seq: stub.seq,
                reason: stub.withheld.to_string(),
            });
        } else {
            self.problems
                .push(Problem::WithheldNotAllowed { seq: stub.seq });
        }
        self.step(&Place::of_stub(stub), false);
    }

    fn step(&mut self, place: &Place, modified: bool) {
        let seq = place.seq;
        if (place.day, place.shard) != (self.day, self.shard) {
            self.problems.push(Problem::WrongSegment { seq });
        }
        self.check_order(seq);
        if place.prev_hash != self.last_hash {
            self.problems.push(Problem::BrokenLink { seq });
        }
        if modified {
            self.problems.push(Problem::Modified { seq });
        }
        self.first_hash.get_or_insert(place.hash);
        self.last_hash = place.hash;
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

    pub(crate) fn finish(mut self, manifest: &Manifest) -> Verification {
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
            withheld: self.withheld,
        }
    }
}

/// A line as read: a record with the hash it should have, or a stub of a withheld record.
enum Line {
    Record(Box<ChainedRecord>, Hash),
    Withheld(Withheld),
}

/// Where a line stands in the chain.
struct Place {
    seq: u64,
    day: Day,
    shard: u32,
    prev_hash: Hash,
    hash: Hash,
}

impl Place {
    fn of(record: &ChainedRecord) -> Place {
        Place {
            seq: record.seq,
            day: record.day,
            shard: record.shard,
            prev_hash: record.prev_hash,
            hash: record.hash,
        }
    }

    fn of_stub(stub: &Withheld) -> Place {
        Place {
            seq: stub.seq,
            day: stub.day,
            shard: stub.shard,
            prev_hash: stub.prev_hash,
            hash: stub.hash,
        }
    }
}

/// Reads a line and, for a record, computes the hash it should have.
fn read_line(line: &str) -> Result<Line, String> {
    let mut value = parse_strict(line).map_err(|error| error.to_string())?;
    if value.get("withheld").is_some() {
        return exact(&value)
            .map(Line::Withheld)
            .map_err(|error| error.to_string());
    }
    let record: ChainedRecord = exact(&value).map_err(|error| error.to_string())?;
    if let Some(map) = value.as_object_mut() {
        map.remove("hash");
    }
    let computed = line_hash(record.prev_hash, &value).map_err(|error| error.to_string())?;
    Ok(Line::Record(Box::new(record), computed))
}
