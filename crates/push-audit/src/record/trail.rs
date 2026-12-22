//! Payloads about the trail itself: settings, recording state, outages, access and erasure.
//!
//! These kinds have no family, so they are always recorded while audit is on.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::time::{Day, Timestamp};
use crate::label::Label;

/// The effective settings at start, when they changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigApplied {
    pub settings: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
}

/// A conversation became recorded or stopped being recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingChanged {
    pub recorded: bool,
    pub reason: Label,
    pub retention_days: u32,
}

/// An account opted out of the trail or back in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptOutChanged {
    pub subject: Uuid,
    pub opted_out: bool,
}

/// A period when the sink was down, with how many records waited or were refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkOutage {
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    pub buffered: u64,
    pub refused: u64,
}

/// Nothing proves that the archive refuses changes: push-audit ran with the development
/// override on an archive it cannot verify, such as a store of local files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveUnverified {
    /// The kind of store, such as `file`.
    pub backend: Label,
    pub reason: Label,
}

/// An outbox row that held no valid record was moved aside, so the trail has a gap there. The
/// row's contents stay with the operator, never in the trail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxQuarantined {
    /// The id of the outbox row.
    pub outbox_id: u64,
    /// Why it could not be read, such as `invalid_json`.
    pub reason: Label,
}

/// What an admin did with the trail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessAction {
    Export,
    Load,
    Query,
    /// The admin read the status of the trail.
    Status,
    /// The admin rebuilt the ledger from the archive.
    RebuildLedger,
    /// The admin destroyed the data keys of an account. The target names it.
    Erase,
}

/// How a person or agent filter matches records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterMode {
    /// Records the account caused.
    Author,
    /// Records of conversations the account was a member of.
    Member,
    Both,
}

/// A filter on a person or agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorFilter {
    pub id: Uuid,
    pub mode: FilterMode,
}

/// The filters of an export, load or query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<ActorFilter>,
    pub from_day: Day,
    pub to_day: Day,
}

/// An export, load, query, status read or ledger rebuild of the trail by an admin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailAccessed {
    pub action: AccessAction,
    /// The filters, or `None` for an action that has none, such as a status read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<AccessFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The export that this record is about, on the intent and the completing record of an
    /// export. It is the name of the package's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_id: Option<Uuid>,
}

/// The copy of an attachment's bytes could not be made, so the archive holds its hash only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentCopyFailed {
    pub attachment_id: Uuid,
    /// The archive object that the record of the send named for the copy.
    pub object: String,
    pub reason: Label,
}

/// The data keys of an account were destroyed, so its sealed payloads can no longer be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysDestroyed {
    pub subject: Uuid,
    /// The months of the destroyed keys, as `YYYY-MM`.
    pub months: Vec<String>,
    pub reason: Label,
}
