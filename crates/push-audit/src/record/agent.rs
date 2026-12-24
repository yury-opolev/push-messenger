//! Payloads of agent turns, tool calls, MCP traffic and permission prompts.
//!
//! The record's correlation ties them to the message that started the turn.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::time::Timestamp;
use crate::label::Label;
use crate::redact::{Arguments, Destination};

/// A step in the life of an agent turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPhase {
    Started,
    Finished,
    Failed,
    Interrupted,
    Cancelled,
    TimedOut,
}

/// The software that produced a turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub backend_name: Label,
    pub backend_version: Label,
    /// Only when the backend reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_version: Option<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_version: Option<Label>,
}

/// An agent turn started or ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnChanged {
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    /// An error code, such as `backend_exited`. Error messages are free text, so they are
    /// never recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Label>,
}

/// What the policy did with an action. Refused and blocked attempts are recorded too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutcome {
    Allowed,
    Held,
    Refused,
    Blocked,
}

/// A tool call of an agent, such as `send_message`, and its outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionTaken {
    /// The id of this attempt. A held action's `held_action.decided` record carries it too.
    pub action_id: Uuid,
    pub action: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Uuid>,
    /// Left out with `content: metadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Arguments>,
    /// The agent sent arguments that the server refused to keep: too big, not JSON or holding
    /// a secret. Independent of the policy's reason.
    #[serde(default, skip_serializing_if = "is_false")]
    pub arguments_refused: bool,
    pub outcome: ActionOutcome,
    /// A reason code of the policy, such as `not_allowed_by_owner`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_status: Option<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Whether an MCP call belongs to one known turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationQuality {
    Exact,
    /// Turns overlapped, so the call lists every candidate turn.
    Ambiguous,
}

/// How an MCP request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpStatus {
    Ok,
    Error,
    TimedOut,
    Cancelled,
}

/// One MCP request through the tray. Never tokens, never the result itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCall {
    pub connection: Label,
    pub destination: Destination,
    pub method: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<Label>,
    /// Left out with `content: metadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Arguments>,
    /// The agent sent arguments that the server refused to keep: too big, not JSON or holding
    /// a secret. Independent of the policy's reason.
    #[serde(default, skip_serializing_if = "is_false")]
    pub arguments_refused: bool,
    pub status: McpStatus,
    /// The JSON-RPC error code, with an error status. The error message is never recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_size: Option<u64>,
    pub duration_ms: u64,
    pub correlation: CorrelationQuality,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_turns: Vec<Uuid>,
}

/// An answer to a backend permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allowed,
    Denied,
    Expired,
}

/// A person answered a permission prompt of the backend, or it expired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDecided {
    pub request: Label,
    pub decision: PermissionDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approver: Option<Uuid>,
    /// When the prompt opened, so one record holds both ends of the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<Timestamp>,
}

/// The loop guard of an older bridge paused a chat between agents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopPaused {
    pub reason: Label,
}

/// Events of an agent that the trail does not hold, counted so the gap is visible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionsDropped {
    /// Dropped by the agent's bridge because its buffer was full.
    pub buffer_full: u32,
    /// Refused by the server because the agent was not a member of their conversation.
    pub not_member: u32,
}

fn is_false(value: &bool) -> bool {
    !value
}
