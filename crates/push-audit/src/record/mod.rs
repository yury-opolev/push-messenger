//! The audit record: one JSON line per event, versioned `"v":1`.
//!
//! A service builds an [`AuditRecord`]. The sink writer chains it into a segment, which adds the
//! schema version, the day, shard and sequence number, the time it was written and the hashes.

mod actor;
pub mod agent;
pub mod chat;
mod kind;
pub mod system;
mod time;
pub mod trail;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::canonical::Bytes;

pub use actor::{Actor, ActorKind, Member};
pub use kind::{Payload, RecordKind};
pub use time::{Day, Timestamp};

/// The version of the record schema, written as `"v":1`. Readers refuse other versions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct RecordVersion;

impl TryFrom<u64> for RecordVersion {
    type Error = String;

    fn try_from(version: u64) -> Result<Self, String> {
        if version == 1 {
            Ok(RecordVersion)
        } else {
            Err(format!("unsupported record version {version}"))
        }
    }
}

impl From<RecordVersion> for u64 {
    fn from(_: RecordVersion) -> Self {
        1
    }
}

/// One event for the trail, as a service builds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub id: Uuid,
    /// Server time of the event. It is authoritative.
    pub occurred_at: Timestamp,
    /// The time the client gave, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ts: Option<Timestamp>,
    pub actor: Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<Uuid>,
    /// The members, on the first record of a conversation and on membership changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members_at_time: Option<Vec<Member>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<Correlation>,
    pub config_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    #[serde(flatten)]
    pub body: Body,
}

/// The ids that tie an agent's actions and messages to the message that triggered its turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correlation {
    pub correlation_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_message_id: Option<Uuid>,
}

/// The kind and payload of a record, in clear or sealed.
///
/// With `erasure: cryptoShred`, the payload is sealed with a data key of the actor. The kind
/// stays readable. Destroying the key makes the payload unreadable but keeps the chain intact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Body {
    /// Written as `"kind"` and `"payload"`.
    Plain(Payload),
    /// Written as `"kind"` and `"sealed"`.
    Sealed(SealedBody),
}

impl Body {
    /// The kind of the record.
    pub fn kind(&self) -> RecordKind {
        match self {
            Body::Plain(payload) => payload.kind(),
            Body::Sealed(sealed) => sealed.kind,
        }
    }
}

/// A sealed payload with its kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedBody {
    pub kind: RecordKind,
    pub sealed: Sealed,
}

/// The payload as canonical JSON, encrypted with a data key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// The data key: one for each account and month.
    pub key_id: String,
    pub nonce: Bytes,
    pub ciphertext: Bytes,
}
