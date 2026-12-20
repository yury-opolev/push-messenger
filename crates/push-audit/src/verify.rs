//! Verification of archived days: every gap, reordering, change, insertion and deletion of a
//! record, and every broken link between manifests, is reported.

use serde_json::Value;

use crate::chain::{ChainedRecord, line_hash};
use crate::hash::Hash;
use crate::manifest::{Manifest, ManifestObject};
use crate::record::Day;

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
    #[error("the manifest of {day} is missing")]
    MissingDay { day: Day },
}

/// The outcome of a verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verification {
    pub records: u64,
    pub problems: Vec<Problem>,
    /// The hash of the last manifest: the genesis that the next day must link to.
    pub next_genesis: Hash,
}

/// Verifies consecutive days of one shard. `genesis` is what the first manifest links to.
pub fn verify_days(genesis: Hash, days: &[ArchiveDay]) -> Verification {
    let mut total = Verification {
        records: 0,
        problems: Vec::new(),
        next_genesis: genesis,
    };
    let mut previous: Option<Day> = None;
    for day in days {
        let expected = previous.map(Day::next);
        if let Some(expected) = expected.filter(|expected| *expected != day.manifest.day) {
            total.problems.push(Problem::MissingDay { day: expected });
        }
        let verification = verify_day(total.next_genesis, day);
        total.records += verification.records;
        total.problems.extend(verification.problems);
        total.next_genesis = verification.next_genesis;
        previous = Some(day.manifest.day);
    }
    total
}

/// Verifies one day of one shard. `genesis` is the hash of the manifest before it.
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

fn check_objects(day: &ArchiveDay, problems: &mut Vec<Problem>) {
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
        self.expected_seq = self.expected_seq.max(seq + 1);
        if record.prev_hash != self.last_hash {
            self.problems.push(Problem::BrokenLink { seq });
        }
        if computed != record.hash {
            self.problems.push(Problem::Modified { seq });
        }
        self.first_hash.get_or_insert(record.hash);
        self.last_hash = record.hash;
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
            problems: self.problems,
            next_genesis: manifest.hash(),
        }
    }
}

/// Reads a record line and computes the hash it should have.
fn read_line(line: &str) -> Result<(ChainedRecord, Hash), String> {
    let mut value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    let record: ChainedRecord =
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    if let Value::Object(map) = &mut value {
        map.remove("hash");
    }
    let computed = line_hash(record.prev_hash, &value).map_err(|error| error.to_string())?;
    Ok((record, computed))
}
