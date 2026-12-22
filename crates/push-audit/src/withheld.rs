//! Withheld lines: what stands in an export for a record whose retention has expired.
//!
//! A stub keeps the place of the record in the chain, with its sequence number and both
//! hashes. It drops the content. A verifier can link it to the lines around it, but it cannot
//! recompute its hash, so it proves the chain is continuous and not that the content is intact.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{CanonicalError, canonical_json};
use crate::chain::decode_line;
use crate::hash::Hash;
use crate::label::Label;
use crate::record::Day;

/// A withheld line as read back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withheld {
    pub day: Day,
    pub shard: u32,
    pub seq: u64,
    pub prev_hash: Hash,
    pub hash: Hash,
    /// Why the content is withheld, such as `retention_expired`.
    pub withheld: Label,
}

/// Why a line cannot be withheld.
#[derive(Debug, thiserror::Error)]
pub enum WithholdError {
    #[error("only a chained record line can be withheld: {0}")]
    NotARecord(serde_json::Error),
    #[error("the reason is not a label")]
    Reason,
    #[error(transparent)]
    Canonical(#[from] CanonicalError),
}

/// The stub of a chained record line, as one canonical JSON line.
pub fn withhold(line: &str, reason: &str) -> Result<String, WithholdError> {
    let record = decode_line(line).map_err(WithholdError::NotARecord)?;
    let stub = Withheld {
        day: record.day,
        shard: record.shard,
        seq: record.seq,
        prev_hash: record.prev_hash,
        hash: record.hash,
        withheld: reason.parse().map_err(|_| WithholdError::Reason)?,
    };
    let value = serde_json::to_value(&stub).unwrap_or(Value::Null);
    canonical_json(&value).map_err(WithholdError::from)
}
