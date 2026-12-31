//! The events the bridge records, built as the protocol's own messages: turns, tool calls
//! with what the policy did, permission decisions and MCP calls.

use push_audit::Arguments;
use push_bridge_control::{McpOutcome, McpRecord};
use push_sdk::agent_actions::{
    AgentMcpCall, AgentMcpStatus, AgentOutcome, AgentPermission, AgentPermissionDecision,
    AgentProvenance, AgentToolCall, AgentTurn, AgentTurnPhase, agent_action::Event,
};
use push_sdk::{ConversationId, UserId};
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use super::ids::Placed;
use crate::actions::{Action, ActionCode, ActionResult, parse_group};

/// The most bytes of arguments in one event: what the server accepts.
const ARGUMENTS_MAX: usize = 4 * 1024;
/// The longest error code recorded for a turn.
const ERROR_MAX: usize = 64;

/// How a turn ended, as the bridge sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Finished,
    Interrupted,
    /// The bridge cut the turn off, for example to restart the backend.
    Cancelled,
    /// The backend process stopped.
    Exited,
}

/// What a person decided about a request of the backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Denied,
    Expired,
}

impl From<Decision> for AgentPermissionDecision {
    fn from(decision: Decision) -> Self {
        match decision {
            Decision::Allowed => Self::Allowed,
            Decision::Denied => Self::Denied,
            Decision::Expired => Self::Expired,
        }
    }
}

/// An error code safe to record: a short plain word, else a fixed one.
pub(super) fn code_of(text: &str) -> String {
    let plain = !text.is_empty()
        && text.len() <= ERROR_MAX
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c));
    if plain {
        text.to_owned()
    } else {
        "backend_error".to_owned()
    }
}

/// The text as a label the server accepts: ASCII letters, digits and `._-/:+@`, at most 128,
/// other characters becoming `-`. Text that is still no label, such as one that looks like a
/// secret, becomes empty, which means unknown.
pub(super) fn label_of(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-/:+@".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(128)
        .collect();
    match push_audit::Label::parse(&cleaned) {
        Ok(label) => label.as_str().to_owned(),
        Err(_) => String::new(),
    }
}

fn is_timeout(code: &str) -> bool {
    let code = code.to_ascii_lowercase();
    code.contains("timeout") || code.contains("timed_out")
}

/// The turn event of a turn that ended.
pub(super) fn ended(end: End, error: Option<&str>) -> Event {
    let (phase, error) = match (end, error) {
        (End::Exited, _) => (AgentTurnPhase::Failed, "backend_exited".to_owned()),
        (_, Some(code)) if is_timeout(code) => (AgentTurnPhase::TimedOut, code.to_owned()),
        (_, Some(code)) => (AgentTurnPhase::Failed, code.to_owned()),
        (End::Cancelled, None) => (AgentTurnPhase::Cancelled, String::new()),
        (End::Interrupted, None) => (AgentTurnPhase::Interrupted, String::new()),
        (End::Finished, None) => (AgentTurnPhase::Finished, String::new()),
    };
    Event::Turn(AgentTurn {
        phase: phase.into(),
        provenance: None,
        error,
    })
}

/// The turn event of a turn that started.
pub(super) fn started(provenance: AgentProvenance) -> Event {
    Event::Turn(AgentTurn {
        phase: AgentTurnPhase::Started.into(),
        provenance: Some(provenance),
        error: String::new(),
    })
}

/// A backend's action, noted when it starts, so its record has what it asked and how long
/// it took when the server answers.
#[derive(Debug, Clone)]
pub struct ActionNote {
    pub kind: &'static str,
    /// The action's id in the trail, unless the server gave it one.
    id: Uuid,
    arguments: Option<Value>,
    pub(crate) started: Instant,
}

impl ActionNote {
    /// `image` is the path as it may be recorded: inside the allowed roots, else a marker.
    pub fn of(action: &Action, image: Option<String>) -> Self {
        Self {
            kind: action.kind(),
            id: Uuid::now_v7(),
            arguments: arguments_of(action, image),
            started: Instant::now(),
        }
    }
}

/// What the action asked, without the texts that are recorded as messages.
fn arguments_of(action: &Action, image: Option<String>) -> Option<Value> {
    match action {
        Action::RequestContact { handle } => Some(json!({ "handle": handle })),
        Action::SendMessage { to, .. } => Some(json!({ "to": to.to_string() })),
        Action::CreateGroup { name, members } => Some(json!({ "name": name, "members": members })),
        Action::Invite { group, member } => Some(json!({ "group": group, "member": member })),
        Action::Call { to, reason } => Some(json!({ "to": to.to_string(), "reason": reason })),
        Action::SendImage { .. } => image.map(|path| json!({ "path": path })),
        Action::SendFile { to, .. } => {
            image.map(|path| json!({ "path": path, "to": to.to_string() }))
        }
        Action::NotifyOwner { .. } | Action::Outgoing | Action::ListSessions => None,
    }
}

/// The arguments as the server may keep them: redacted, and small enough.
fn arguments_json(arguments: Option<Value>) -> String {
    let Some(arguments) = arguments else {
        return String::new();
    };
    let text = Arguments::redacted(arguments).as_value().to_string();
    if text.len() > ARGUMENTS_MAX {
        String::new()
    } else {
        text
    }
}

/// What the policy did with an action, and the reason when it did not just allow it.
fn outcome_of(code: ActionCode) -> (AgentOutcome, &'static str) {
    match code {
        ActionCode::Done => (AgentOutcome::Allowed, ""),
        ActionCode::WaitingForOwner => (AgentOutcome::Held, code.as_str()),
        ActionCode::NotAllowedByOwner | ActionCode::NotAllowed | ActionCode::ContactUnavailable => {
            (AgentOutcome::Refused, code.as_str())
        }
        ActionCode::RateLimited | ActionCode::ContactRequestsPaused => {
            (AgentOutcome::Blocked, code.as_str())
        }
        _ => (AgentOutcome::Allowed, ""),
    }
}

fn bytes_of(id: Option<Uuid>) -> Vec<u8> {
    id.map_or_else(Vec::new, |id| id.as_bytes().to_vec())
}

/// The tool call event of an action that got `result`.
pub(super) fn tool_call(note: ActionNote, result: &ActionResult) -> Event {
    let (outcome, reason) = outcome_of(result.code);
    let action_id = result
        .action_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .unwrap_or(note.id);
    let target = result
        .conversation
        .as_deref()
        .and_then(|text| parse_group(text).map(|conversation| conversation.0));
    let elapsed = note.started.elapsed().as_millis();
    Event::ToolCall(AgentToolCall {
        action: note.kind.to_owned(),
        action_id: bytes_of(Some(action_id)),
        target: bytes_of(target),
        arguments_json: arguments_json(note.arguments),
        outcome: outcome.into(),
        reason: reason.to_owned(),
        result_status: result.code.as_str().to_owned(),
        result_size: None,
        duration_ms: Some(u64::try_from(elapsed).unwrap_or(u64::MAX)),
    })
}

/// The permission event: `opened_ms` is when the request was shown, `approver` who answered.
pub(super) fn permission(
    request: &str,
    decision: Decision,
    approver: Option<UserId>,
    opened_ms: i64,
) -> Event {
    Event::Permission(AgentPermission {
        request: request.to_owned(),
        decision: AgentPermissionDecision::from(decision).into(),
        approver: bytes_of(approver.map(|user| user.0)),
        opened_ts: Some(opened_ms.saturating_mul(1_000)),
    })
}

/// The MCP event of a record from a control client, placed in a turn or not. The arguments are
/// redacted again here: a control client's word is not enough.
pub(super) fn mcp_call(record: McpRecord, placed: &Placed) -> Event {
    let status = match record.status {
        McpOutcome::Ok => AgentMcpStatus::Ok,
        McpOutcome::Error => AgentMcpStatus::Error,
        McpOutcome::TimedOut => AgentMcpStatus::TimedOut,
        McpOutcome::Cancelled => AgentMcpStatus::Cancelled,
    };
    let candidates = match placed {
        Placed::Ambiguous(turns) => turns.iter().map(|turn| turn.as_bytes().to_vec()).collect(),
        Placed::Exact(..) => Vec::new(),
    };
    Event::McpCall(AgentMcpCall {
        connection: record.connection,
        destination: record.destination,
        method: record.method,
        tool: record.tool.unwrap_or_default(),
        arguments_json: arguments_json(record.arguments),
        status: status.into(),
        error_code: record.error_code,
        result_size: record.result_size,
        duration_ms: record.duration_ms,
        ambiguous: matches!(placed, Placed::Ambiguous(_)),
        candidate_turns: candidates,
    })
}

/// The owner's conversation, or the one an action names, as bytes for a record.
pub(super) fn conversation_bytes(conversation: Option<ConversationId>) -> Vec<u8> {
    bytes_of(conversation.map(|conversation| conversation.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Target;

    fn note(action: &Action) -> ActionNote {
        ActionNote::of(action, None)
    }

    fn call_of(event: Event) -> AgentToolCall {
        let Event::ToolCall(call) = event else {
            panic!("a tool call");
        };
        call
    }

    #[test]
    fn the_outcome_table_follows_what_the_policy_did() {
        let cases = [
            (ActionCode::Done, AgentOutcome::Allowed, ""),
            (ActionCode::Queued, AgentOutcome::Allowed, ""),
            (
                ActionCode::WaitingForOwner,
                AgentOutcome::Held,
                "waiting_for_owner",
            ),
            (
                ActionCode::NotAllowedByOwner,
                AgentOutcome::Refused,
                "not_allowed_by_owner",
            ),
            (ActionCode::NotAllowed, AgentOutcome::Refused, "not_allowed"),
            (
                ActionCode::RateLimited,
                AgentOutcome::Blocked,
                "rate_limited",
            ),
            (
                ActionCode::ContactUnavailable,
                AgentOutcome::Refused,
                "contact_unavailable",
            ),
            (
                ActionCode::ContactRequestsPaused,
                AgentOutcome::Blocked,
                "contact_requests_paused",
            ),
            (ActionCode::NotFound, AgentOutcome::Allowed, ""),
            (ActionCode::Failed, AgentOutcome::Allowed, ""),
        ];

        for (code, outcome, reason) in cases {
            let result = ActionResult::new(code, "detail");
            let call = call_of(tool_call(note(&Action::Outgoing), &result));

            assert_eq!(call.outcome, i32::from(outcome), "{code:?}");
            assert_eq!(call.reason, reason, "{code:?}");
            assert_eq!(call.result_status, code.as_str());
        }
    }

    #[test]
    fn a_held_action_uses_the_servers_action_id() {
        let id = Uuid::now_v7();
        let mut result = ActionResult::new(ActionCode::WaitingForOwner, "waiting");
        result.action_id = Some(id.to_string());

        let call = call_of(tool_call(note(&Action::Outgoing), &result));

        assert_eq!(call.action_id, id.as_bytes());
    }

    #[test]
    fn an_action_without_a_server_id_gets_its_own() {
        let call = call_of(tool_call(
            note(&Action::Outgoing),
            &ActionResult::done("ok"),
        ));

        assert_eq!(call.action_id.len(), 16);
    }

    #[test]
    fn the_arguments_leave_out_the_texts_that_are_messages() {
        let action = Action::SendMessage {
            to: Target::Handle("bob".into()),
            text: "the private text".into(),
        };

        let call = call_of(tool_call(note(&action), &ActionResult::done("ok")));

        assert_eq!(call.arguments_json, r#"{"to":"@bob"}"#);
    }

    #[test]
    fn an_image_path_is_recorded_only_as_the_core_allows() {
        let action = Action::SendImage {
            path: "/secret/key.png".into(),
            caption: None,
        };
        let outside = ActionNote::of(&action, Some("[outside roots]".into()));
        let unknown = ActionNote::of(&action, None);

        assert_eq!(
            call_of(tool_call(outside, &ActionResult::done("ok"))).arguments_json,
            r#"{"path":"[outside roots]"}"#
        );
        assert!(
            call_of(tool_call(unknown, &ActionResult::done("ok")))
                .arguments_json
                .is_empty()
        );
    }

    #[test]
    fn a_sent_file_is_recorded_with_its_addressee_and_a_path_only_as_the_core_allows() {
        let action = Action::SendFile {
            path: "/secret/key.pem".into(),
            caption: Some("the caption".into()),
            to: Target::Handle("bob".into()),
        };
        let note = ActionNote::of(&action, Some("[outside roots]".into()));

        assert_eq!(
            call_of(tool_call(note, &ActionResult::done("ok"))).arguments_json,
            r#"{"path":"[outside roots]","to":"@bob"}"#
        );
    }

    #[test]
    fn a_secret_in_the_arguments_is_redacted() {
        let action = Action::RequestContact {
            handle: "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        };

        let call = call_of(tool_call(note(&action), &ActionResult::done("ok")));

        assert_eq!(call.arguments_json, r#"{"handle":"[redacted]"}"#);
    }

    #[test]
    fn the_target_is_the_conversation_the_action_used() {
        let conversation = ConversationId(Uuid::now_v7());
        let result = ActionResult::done("ok").with_conversation(conversation.to_string());

        let call = call_of(tool_call(note(&Action::Outgoing), &result));

        assert_eq!(call.target, conversation.0.as_bytes());
    }

    #[test]
    fn turn_phases_follow_how_the_turn_ended() {
        let phase = |end, error| {
            let Event::Turn(turn) = ended(end, error) else {
                panic!("a turn");
            };
            (turn.phase, turn.error)
        };

        assert_eq!(
            phase(End::Finished, None),
            (AgentTurnPhase::Finished.into(), String::new())
        );
        assert_eq!(
            phase(End::Interrupted, None).0,
            i32::from(AgentTurnPhase::Interrupted)
        );
        assert_eq!(
            phase(End::Cancelled, None).0,
            i32::from(AgentTurnPhase::Cancelled)
        );
        assert_eq!(
            phase(End::Exited, None),
            (AgentTurnPhase::Failed.into(), "backend_exited".to_owned())
        );
        assert_eq!(
            phase(End::Finished, Some("-32603")),
            (AgentTurnPhase::Failed.into(), "-32603".to_owned())
        );
        assert_eq!(
            phase(End::Finished, Some("request_timeout")),
            (
                AgentTurnPhase::TimedOut.into(),
                "request_timeout".to_owned()
            )
        );
    }

    #[test]
    fn an_error_code_that_could_carry_text_becomes_a_fixed_word() {
        assert_eq!(code_of("-32603"), "-32603");
        assert_eq!(code_of("the file /home/me/x failed"), "backend_error");
        assert_eq!(code_of(&"a".repeat(65)), "backend_error");
        assert_eq!(code_of(""), "backend_error");
    }

    #[test]
    fn arguments_over_four_kib_are_left_out() {
        let record = McpRecord {
            connection: "notes".into(),
            destination: "host.example".into(),
            method: "tools/call".into(),
            tool: Some("search".into()),
            arguments: Some(json!({ "text": "a".repeat(ARGUMENTS_MAX) })),
            status: McpOutcome::Ok,
            error_code: None,
            result_size: None,
            started_ms: 0,
            duration_ms: 1,
        };

        let Event::McpCall(call) = mcp_call(record, &Placed::Ambiguous(Vec::new())) else {
            panic!("an MCP call");
        };

        assert!(call.arguments_json.is_empty());
        assert!(call.ambiguous);
    }

    #[test]
    fn floats_in_mcp_arguments_are_sent_as_text() {
        let record = McpRecord {
            connection: "notes".into(),
            destination: "host.example".into(),
            method: "tools/call".into(),
            tool: None,
            arguments: Some(json!({ "ratio": 0.5, "count": 3 })),
            status: McpOutcome::Error,
            error_code: Some(-32602),
            result_size: Some(9),
            started_ms: 0,
            duration_ms: 1,
        };

        let Event::McpCall(call) = mcp_call(record, &Placed::Ambiguous(Vec::new())) else {
            panic!("an MCP call");
        };

        assert_eq!(call.arguments_json, r#"{"count":3,"ratio":"0.5"}"#);
        assert_eq!(call.error_code, Some(-32602));
    }

    #[test]
    fn a_permission_names_who_decided_and_when_it_opened() {
        let owner = UserId(Uuid::now_v7());

        let Event::Permission(decided) = permission("permission", Decision::Denied, Some(owner), 5)
        else {
            panic!("a permission");
        };

        assert_eq!(decided.decision, i32::from(AgentPermissionDecision::Denied));
        assert_eq!(decided.approver, owner.0.as_bytes());
        assert_eq!(decided.opened_ts, Some(5_000));
    }
}
