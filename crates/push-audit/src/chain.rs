//! The hash chain: each record's hash covers the hash before it, per day and shard.
//!
//! `hash = SHA-256(prev_hash ‖ canonical(record without hash))`, where `prev_hash` is the 32 raw
//! bytes. The first record of a segment links to the hash of the previous day's manifest.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{CanonicalError, canonical_json};
use crate::hash::Hash;
use crate::manifest::{Manifest, ManifestObject};
use crate::record::{AuditRecord, Day, RecordVersion, Timestamp};
use crate::strict::decode_exact;

/// The unit of a chain: one day of one shard. Its manifest id is `<day>/<shard>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Segment {
    pub day: Day,
    pub shard: u32,
}

/// A record as the archive holds it: the service's record with its place in the chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainedRecord {
    pub v: RecordVersion,
    pub day: Day,
    pub shard: u32,
    /// Starts at 1 in each segment and has no gaps.
    pub seq: u64,
    /// When the sink writer chained the record.
    pub recorded_at: Timestamp,
    pub prev_hash: Hash,
    pub hash: Hash,
    #[serde(flatten)]
    pub record: AuditRecord,
}

/// A chained record as one canonical JSON line, without the line break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainedLine {
    pub seq: u64,
    pub hash: Hash,
    pub text: String,
}

/// Reads a record line of the archive. A repeated or unknown key, at any depth, is refused.
pub fn decode_line(text: &str) -> Result<ChainedRecord, serde_json::Error> {
    decode_exact(text)
}

/// The hash of a record line, given as JSON without its `hash` key.
pub(crate) fn line_hash(previous: Hash, without_hash: &Value) -> Result<Hash, CanonicalError> {
    let text = canonical_json(without_hash)?;
    Ok(Hash::of(&[&previous.0, text.as_bytes()]))
}

/// Where the chain of a segment that holds records ends: enough to continue it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainEnd {
    /// The hash of the first record.
    pub first_hash: Hash,
    /// The sequence number and hash of the last record.
    pub last_seq: u64,
    pub last_hash: Hash,
}

/// Chains the records of one segment, in the order they are appended.
#[derive(Clone, Debug)]
pub struct ChainWriter {
    segment: Segment,
    genesis: Hash,
    records: u64,
    first_hash: Option<Hash>,
    last_hash: Hash,
}

impl ChainWriter {
    /// A new segment. `genesis` is the hash of the previous day's manifest of the same shard,
    /// or [`Hash::ZERO`] for the first segment of the shard.
    pub fn new(segment: Segment, genesis: Hash) -> ChainWriter {
        ChainWriter {
            segment,
            genesis,
            records: 0,
            first_hash: None,
            last_hash: genesis,
        }
    }

    /// Continues a segment after a restart, from its first and last chained records.
    pub fn resume(
        segment: Segment,
        genesis: Hash,
        first: &ChainedRecord,
        last: &ChainedRecord,
    ) -> ChainWriter {
        let end = ChainEnd {
            first_hash: first.hash,
            last_seq: last.seq,
            last_hash: last.hash,
        };
        ChainWriter::resume_at(segment, genesis, end)
    }

    /// Continues a segment after a restart, from where its chain ends.
    pub fn resume_at(segment: Segment, genesis: Hash, end: ChainEnd) -> ChainWriter {
        ChainWriter {
            segment,
            genesis,
            records: end.last_seq,
            first_hash: Some(end.first_hash),
            last_hash: end.last_hash,
        }
    }

    pub fn segment(&self) -> Segment {
        self.segment
    }

    /// Chains a record. A record without a canonical form is refused and changes nothing.
    pub fn append(
        &mut self,
        record: AuditRecord,
        recorded_at: Timestamp,
    ) -> Result<ChainedLine, CanonicalError> {
        let seq = self.records + 1;
        let chained = ChainedRecord {
            v: RecordVersion,
            day: self.segment.day,
            shard: self.segment.shard,
            seq,
            recorded_at,
            prev_hash: self.last_hash,
            hash: Hash::ZERO,
            record,
        };
        let mut value = serde_json::to_value(&chained).unwrap_or_default();
        if let Value::Object(map) = &mut value {
            map.remove("hash");
        }
        let hash = line_hash(self.last_hash, &value)?;
        if let Value::Object(map) = &mut value {
            map.insert("hash".to_string(), Value::from(hash.to_string()));
        }
        let text = canonical_json(&value)?;
        self.records = seq;
        self.first_hash.get_or_insert(hash);
        self.last_hash = hash;
        Ok(ChainedLine { seq, hash, text })
    }

    pub fn records(&self) -> u64 {
        self.records
    }

    /// The hash of the last record, or the genesis while the segment is empty.
    pub fn last_hash(&self) -> Hash {
        self.last_hash
    }

    /// The manifest of the finished segment, listing the objects that hold its records.
    pub fn manifest(&self, objects: Vec<ManifestObject>) -> Manifest {
        Manifest {
            v: RecordVersion,
            day: self.segment.day,
            shard: self.segment.shard,
            previous: self.genesis,
            objects,
            records: self.records,
            first_hash: self.first_hash,
            last_hash: self.first_hash.map(|_| self.last_hash),
        }
    }
}
