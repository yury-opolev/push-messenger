//! The payload of one agent action, from the wire to the audit records. Every text is a
//! label, every destination a host, and arguments the trail may not keep are left out.

use push_audit::record::agent::{
    ActionOutcome, ActionTaken, CorrelationQuality, LoopPaused, McpCall, McpStatus,
    PermissionDecided, PermissionDecision, Provenance, TurnChanged, TurnPhase,
};
use push_audit::record::{Payload, Timestamp};
use push_audit::{Arguments, Destination, Label};
use push_proto::v1::{
    AgentLoopPaused, AgentMcpCall, AgentMcpStatus, AgentOutcome, AgentPermission,
    AgentPermissionDecision, AgentProvenance, AgentToolCall, AgentTurn, AgentTurnPhase,
    agent_action,
};
use tonic::Status;
use uuid::Uuid;

use crate::convert::{from_micros, invalid};
use crate::correlation::optional_id;

/// The longest arguments the server takes, in bytes of JSON.
pub(super) const MAX_ARGUMENTS_BYTES: usize = 4096;

/// The most turns that one MCP call may name as candidates.
const MAX_CANDIDATE_TURNS: usize = 32;

/// The payload of `event`. `None` drops the event: an MCP call to a destination that is
/// not a plain host.
pub(super) fn payload(event: agent_action::Event) -> Result<Option<Payload>, Status> {
    Ok(Some(match event {
        agent_action::Event::Turn(turn) => Payload::TurnChanged(turned(turn)?),
        agent_action::Event::ToolCall(call) => Payload::ActionTaken(tool_call(call)?),
        agent_action::Event::McpCall(call) => {
            return mcp_call(call).map(|call| call.map(Payload::McpCall));
        }
        agent_action::Event::Permission(decision) => {
            Payload::PermissionDecided(permission(decision)?)
        }
        agent_action::Event::LoopPaused(paused) => Payload::LoopPaused(loop_paused(paused)?),
    }))
}

fn label(text: &str, field: &str) -> Result<Label, Status> {
    Label::parse(text).map_err(|refusal| invalid(format!("{field}: {refusal}")))
}

/// A label that may be empty, which means none.
fn optional_label(text: &str, field: &str) -> Result<Option<Label>, Status> {
    match text.is_empty() {
        true => Ok(None),
        false => label(text, field).map(Some),
    }
}

/// A software name or version, `unknown` while empty.
pub(super) fn software(text: &str, field: &str) -> Result<Label, Status> {
    label(if text.is_empty() { "unknown" } else { text }, field)
}

/// The arguments as the trail keeps them, and whether they were refused. Arguments over
/// [`MAX_ARGUMENTS_BYTES`], not JSON or holding a secret are refused.
fn arguments(json: &str) -> (Option<Arguments>, bool) {
    if json.is_empty() {
        return (None, false);
    }
    let kept = (json.len() <= MAX_ARGUMENTS_BYTES)
        .then(|| serde_json::from_str::<serde_json::Value>(json).ok())
        .flatten()
        .and_then(|value| Arguments::try_from(value).ok());
    let refused = kept.is_none();
    (kept, refused)
}

fn turned(turn: AgentTurn) -> Result<TurnChanged, Status> {
    let phase = match turn.phase() {
        AgentTurnPhase::Started => TurnPhase::Started,
        AgentTurnPhase::Finished => TurnPhase::Finished,
        AgentTurnPhase::Failed => TurnPhase::Failed,
        AgentTurnPhase::Interrupted => TurnPhase::Interrupted,
        AgentTurnPhase::Cancelled => TurnPhase::Cancelled,
        AgentTurnPhase::TimedOut => TurnPhase::TimedOut,
        AgentTurnPhase::Unspecified => return Err(invalid("phase is required")),
    };
    Ok(TurnChanged {
        phase,
        provenance: turn.provenance.as_ref().map(provenance).transpose()?,
        error: optional_label(&turn.error, "error")?,
    })
}

fn provenance(provenance: &AgentProvenance) -> Result<Provenance, Status> {
    Ok(Provenance {
        backend_name: software(&provenance.backend_name, "backend_name")?,
        backend_version: software(&provenance.backend_version, "backend_version")?,
        model: optional_label(&provenance.model, "model")?,
        bridge_version: optional_label(&provenance.bridge_version, "bridge_version")?,
        tray_version: optional_label(&provenance.tray_version, "tray_version")?,
    })
}

fn tool_call(call: AgentToolCall) -> Result<ActionTaken, Status> {
    let outcome = match call.outcome() {
        AgentOutcome::Allowed => ActionOutcome::Allowed,
        AgentOutcome::Held => ActionOutcome::Held,
        AgentOutcome::Refused => ActionOutcome::Refused,
        AgentOutcome::Blocked => ActionOutcome::Blocked,
        AgentOutcome::Unspecified => return Err(invalid("outcome is required")),
    };
    let (arguments, refused) = arguments(&call.arguments_json);
    let reason = optional_label(&call.reason, "reason")?;
    Ok(ActionTaken {
        action_id: optional_id(&call.action_id, "action_id")?.unwrap_or_else(Uuid::now_v7),
        action: label(&call.action, "action")?,
        target: optional_id(&call.target, "target")?,
        arguments,
        outcome,
        reason: reason.or_else(|| {
            refused
                .then(|| Label::parse("arguments_refused").ok())
                .flatten()
        }),
        result_status: optional_label(&call.result_status, "result_status")?,
        result_size: call.result_size,
        duration_ms: call.duration_ms,
    })
}

fn mcp_call(call: AgentMcpCall) -> Result<Option<McpCall>, Status> {
    let status = match call.status() {
        AgentMcpStatus::Ok => McpStatus::Ok,
        AgentMcpStatus::Error => McpStatus::Error,
        AgentMcpStatus::TimedOut => McpStatus::TimedOut,
        AgentMcpStatus::Cancelled => McpStatus::Cancelled,
        AgentMcpStatus::Unspecified => return Err(invalid("status is required")),
    };
    if call.candidate_turns.len() > MAX_CANDIDATE_TURNS {
        return Err(invalid("too many candidate turns"));
    }
    let Ok(destination) = Destination::parse(&call.destination) else {
        return Ok(None);
    };
    let candidate_turns = call
        .candidate_turns
        .iter()
        .map(|turn| {
            optional_id(turn, "candidate_turns")?
                .ok_or_else(|| invalid("candidate_turns: empty id"))
        })
        .collect::<Result<_, _>>()?;
    let quality = match call.ambiguous {
        true => CorrelationQuality::Ambiguous,
        false => CorrelationQuality::Exact,
    };
    Ok(Some(McpCall {
        connection: label(&call.connection, "connection")?,
        destination,
        method: label(&call.method, "method")?,
        tool: optional_label(&call.tool, "tool")?,
        arguments: arguments(&call.arguments_json).0,
        status,
        error_code: call.error_code,
        result_size: call.result_size,
        duration_ms: call.duration_ms,
        correlation: quality,
        candidate_turns,
    }))
}

fn permission(decision: AgentPermission) -> Result<PermissionDecided, Status> {
    let verdict = match decision.decision() {
        AgentPermissionDecision::Allowed => PermissionDecision::Allowed,
        AgentPermissionDecision::Denied => PermissionDecision::Denied,
        AgentPermissionDecision::Expired => PermissionDecision::Expired,
        AgentPermissionDecision::Unspecified => return Err(invalid("decision is required")),
    };
    Ok(PermissionDecided {
        request: label(&decision.request, "request")?,
        decision: verdict,
        approver: optional_id(&decision.approver, "approver")?,
        opened_at: decision
            .opened_ts
            .map(from_micros)
            .transpose()?
            .map(Timestamp),
    })
}

fn loop_paused(paused: AgentLoopPaused) -> Result<LoopPaused, Status> {
    Ok(LoopPaused {
        reason: label(&paused.reason, "reason")?,
    })
}
