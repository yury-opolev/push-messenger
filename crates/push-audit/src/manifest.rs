//! The daily manifest of a segment: its objects, record count, first and last hash, and the
//! hash of the manifest before it.
//!
//! Each manifest's hash is the genesis of the next day's chain, so the days form one chain.

use serde::{Deserialize, Serialize};

use crate::canonical::canonical_json;
use crate::hash::Hash;
use crate::record::{Day, RecordVersion};
use crate::strict::decode_exact;

/// One finalized archive object of a segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestObject {
    pub name: String,
    pub records: u64,
    /// The SHA-256 of the object's JSON lines.
    pub sha256: Hash,
}

impl ManifestObject {
    /// Describes an object from its JSON lines: one record on each line that is not empty.
    pub fn describe(name: &str, text: &str) -> ManifestObject {
        let records = text.lines().filter(|line| !line.is_empty()).count();
        ManifestObject {
            name: name.to_string(),
            records: u64::try_from(records).unwrap_or(u64::MAX),
            sha256: Hash::of(&[text.as_bytes()]),
        }
    }
}

/// The manifest of one day of one shard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub v: RecordVersion,
    pub day: Day,
    pub shard: u32,
    /// The hash of the previous day's manifest: the genesis of this day's chain.
    pub previous: Hash,
    pub objects: Vec<ManifestObject>,
    pub records: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_hash: Option<Hash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hash: Option<Hash>,
}

impl Manifest {
    /// The manifest as canonical JSON.
    pub fn encode(&self) -> String {
        // A manifest holds only text and whole numbers, so it always has a canonical form.
        canonical_json(&serde_json::to_value(self).unwrap_or_default()).unwrap_or_default()
    }

    /// Reads a manifest. A repeated or unknown key, at any depth, is refused. So the hash of
    /// the manifest read covers all of its contents, as canonical JSON, though not its exact
    /// text.
    pub fn decode(text: &str) -> Result<Manifest, serde_json::Error> {
        decode_exact(text)
    }

    /// The SHA-256 of the canonical JSON: the genesis of the next day's chain.
    pub fn hash(&self) -> Hash {
        Hash::of(&[self.encode().as_bytes()])
    }
}
