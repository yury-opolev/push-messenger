//! The wire events of an agent action as payloads, one by one.

use push_audit::record::Payload;
use push_audit::record::agent::{
    ActionOutcome, CorrelationQuality, McpStatus, PermissionDecision, TurnPhase,
};
use push_proto::v1::agent_action::Event;
use push_proto::v1::{
    AgentLoopPaused, AgentMcpCall, AgentMcpStatus, AgentOutcome, AgentPermission,
    AgentPermissionDecision, AgentProvenance, AgentToolCall, AgentTurn, AgentTurnPhase,
};
use tonic::Code;
use uuid::Uuid;

use super::*;

fn kept(event: Event) -> Payload {
    payload(event).unwrap().expect("the event is kept")
}

fn refused(event: Event) -> String {
    let status = payload(event).unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    status.message().to_string()
}

fn turn(phase: AgentTurnPhase) -> Event {
    Event::Turn(AgentTurn {
        phase: phase.into(),
        ..AgentTurn::default()
    })
}

fn tool(outcome: AgentOutcome) -> AgentToolCall {
    AgentToolCall {
        action: "send_message".into(),
        outcome: outcome.into(),
        ..AgentToolCall::default()
    }
}

fn mcp(status: AgentMcpStatus) -> AgentMcpCall {
    AgentMcpCall {
        connection: "files".into(),
        destination: "mcp.example.com".into(),
        method: "tools/call".into(),
        status: status.into(),
        ..AgentMcpCall::default()
    }
}

#[test]
fn every_turn_phase_maps_and_an_unspecified_one_is_refused() {
    let phases = [
        (AgentTurnPhase::Started, TurnPhase::Started),
        (AgentTurnPhase::Finished, TurnPhase::Finished),
        (AgentTurnPhase::Failed, TurnPhase::Failed),
        (AgentTurnPhase::Interrupted, TurnPhase::Interrupted),
        (AgentTurnPhase::Cancelled, TurnPhase::Cancelled),
        (AgentTurnPhase::TimedOut, TurnPhase::TimedOut),
    ];

    for (wire, phase) in phases {
        let Payload::TurnChanged(changed) = kept(turn(wire)) else {
            panic!("a turn payload");
        };
        assert_eq!(changed.phase, phase);
    }
    assert_eq!(
        refused(turn(AgentTurnPhase::Unspecified)),
        "phase is required"
    );
}

#[test]
fn a_turn_keeps_its_provenance_and_names_unknown_software_unknown() {
    let event = Event::Turn(AgentTurn {
        phase: AgentTurnPhase::Failed.into(),
        error: "tool_crashed".into(),
        provenance: Some(AgentProvenance {
            model: "model-1".into(),
            ..AgentProvenance::default()
        }),
    });

    let Payload::TurnChanged(changed) = kept(event) else {
        panic!("a turn payload");
    };

    let provenance = changed.provenance.unwrap();
    assert_eq!(provenance.backend_name.as_str(), "unknown");
    assert_eq!(provenance.backend_version.as_str(), "unknown");
    assert_eq!(provenance.model.unwrap().as_str(), "model-1");
    assert!(provenance.bridge_version.is_none() && provenance.tray_version.is_none());
    assert_eq!(changed.error.unwrap().as_str(), "tool_crashed");
}

#[test]
fn every_tool_outcome_maps_and_an_unspecified_one_is_refused() {
    let outcomes = [
        (AgentOutcome::Allowed, ActionOutcome::Allowed),
        (AgentOutcome::Held, ActionOutcome::Held),
        (AgentOutcome::Refused, ActionOutcome::Refused),
        (AgentOutcome::Blocked, ActionOutcome::Blocked),
    ];

    for (wire, outcome) in outcomes {
        let Payload::ActionTaken(taken) = kept(Event::ToolCall(tool(wire))) else {
            panic!("an action payload");
        };
        assert_eq!(taken.outcome, outcome);
        assert!(taken.arguments.is_none() && !taken.arguments_refused);
    }
    assert_eq!(
        refused(Event::ToolCall(tool(AgentOutcome::Unspecified))),
        "outcome is required"
    );
}

#[test]
fn a_tool_call_keeps_the_ids_it_names_and_drops_arguments_it_may_not_keep() {
    let (action_id, target) = (Uuid::now_v7(), Uuid::now_v7());
    let mut call = tool(AgentOutcome::Allowed);
    call.action_id = action_id.as_bytes().to_vec();
    call.target = target.as_bytes().to_vec();
    call.arguments_json = r#"{"note":"password=hunter2"}"#.into();

    let Payload::ActionTaken(taken) = kept(Event::ToolCall(call)) else {
        panic!("an action payload");
    };

    assert_eq!(taken.action_id, action_id);
    assert_eq!(taken.target, Some(target));
    assert!(taken.arguments.is_none() && taken.arguments_refused);
}

#[test]
fn every_mcp_status_maps_and_an_unspecified_one_is_refused() {
    let statuses = [
        (AgentMcpStatus::Ok, McpStatus::Ok),
        (AgentMcpStatus::Error, McpStatus::Error),
        (AgentMcpStatus::TimedOut, McpStatus::TimedOut),
        (AgentMcpStatus::Cancelled, McpStatus::Cancelled),
    ];

    for (wire, status) in statuses {
        let Payload::McpCall(call) = kept(Event::McpCall(mcp(wire))) else {
            panic!("an MCP payload");
        };
        assert_eq!(call.status, status);
        assert_eq!(call.correlation, CorrelationQuality::Exact);
    }
    assert_eq!(
        refused(Event::McpCall(mcp(AgentMcpStatus::Unspecified))),
        "status is required"
    );
}

#[test]
fn an_mcp_call_keeps_its_candidate_turns_and_says_when_it_is_ambiguous() {
    let turns = [Uuid::now_v7(), Uuid::now_v7()];
    let mut call = mcp(AgentMcpStatus::Ok);
    call.ambiguous = true;
    call.candidate_turns = turns.iter().map(|id| id.as_bytes().to_vec()).collect();

    let Payload::McpCall(call) = kept(Event::McpCall(call)) else {
        panic!("an MCP payload");
    };

    assert_eq!(call.candidate_turns, turns);
    assert_eq!(call.correlation, CorrelationQuality::Ambiguous);
}

#[test]
fn an_mcp_call_with_too_many_or_empty_candidate_turns_is_refused() {
    let mut many = mcp(AgentMcpStatus::Ok);
    many.candidate_turns = vec![Uuid::now_v7().as_bytes().to_vec(); MAX_CANDIDATE_TURNS + 1];
    let mut empty = mcp(AgentMcpStatus::Ok);
    empty.candidate_turns = vec![Vec::new()];

    assert_eq!(refused(Event::McpCall(many)), "too many candidate turns");
    assert_eq!(refused(Event::McpCall(empty)), "candidate_turns: empty id");
}

#[test]
fn an_mcp_call_to_a_destination_that_is_not_a_host_is_dropped() {
    let mut call = mcp(AgentMcpStatus::Ok);
    call.destination = "https://u:p@mcp.example.com".into();

    assert!(payload(Event::McpCall(call)).unwrap().is_none());
}

#[test]
fn every_permission_decision_maps_and_an_unspecified_one_is_refused() {
    let decisions = [
        (
            AgentPermissionDecision::Allowed,
            PermissionDecision::Allowed,
        ),
        (AgentPermissionDecision::Denied, PermissionDecision::Denied),
        (
            AgentPermissionDecision::Expired,
            PermissionDecision::Expired,
        ),
    ];
    let permission = |decision: AgentPermissionDecision| AgentPermission {
        request: "shell".into(),
        decision: decision.into(),
        opened_ts: Some(1_700_000_000_000_000),
        ..AgentPermission::default()
    };

    for (wire, decision) in decisions {
        let Payload::PermissionDecided(decided) = kept(Event::Permission(permission(wire))) else {
            panic!("a permission payload");
        };
        assert_eq!(decided.decision, decision);
        assert!(decided.opened_at.is_some() && decided.approver.is_none());
    }
    assert_eq!(
        refused(Event::Permission(permission(
            AgentPermissionDecision::Unspecified
        ))),
        "decision is required"
    );
}

#[test]
fn a_paused_loop_names_its_reason() {
    let paused = AgentLoopPaused {
        reason: "budget".into(),
    };

    let Payload::LoopPaused(paused) = kept(Event::LoopPaused(paused)) else {
        panic!("a loop payload");
    };

    assert_eq!(paused.reason.as_str(), "budget");
}
