//! The trail's notes of turns, actions and requests, as the buffer keeps them.

use push_proto::v1::agent_action::Event;
use push_sdk::agent_actions::{AgentAction, AgentOutcome, AgentPermissionDecision, AgentTurnPhase};
use push_sdk::{ConversationId, UserId};
use uuid::Uuid;

use super::*;
use crate::actions::{Action, ActionCode, ActionResult};

fn chat() -> ConversationId {
    ConversationId(Uuid::now_v7())
}

fn turn_of(action: &AgentAction) -> (AgentTurnPhase, String) {
    let Some(Event::Turn(turn)) = &action.event else {
        panic!("a turn event, got {:?}", action.event);
    };
    (
        AgentTurnPhase::try_from(turn.phase).unwrap(),
        turn.error.clone(),
    )
}

fn id(bytes: &[u8]) -> Uuid {
    Uuid::from_slice(bytes).unwrap()
}

fn done() -> (ActionNote, ActionResult) {
    let action = Action::RequestContact {
        handle: "bob".into(),
    };
    (ActionNote::of(&action, None), ActionResult::done("ok"))
}

#[test]
fn a_prompted_turn_records_its_trigger_provenance_and_conversation() {
    let trail = Trail::new();
    trail.set_backend("coda", Some("1.2.3"));
    let (conversation, message) = (chat(), Uuid::now_v7());
    trail.inbound(conversation, message);

    trail.turn_started(TurnKey::Owner, Some(conversation), true, 1_000);
    trail.turn_ended(TurnKey::Owner, End::Finished, 2_000);

    let kept = trail.buffered();
    assert_eq!(kept.len(), 2);
    let Some(Event::Turn(started)) = &kept[0].event else {
        panic!("a turn");
    };
    let provenance = started.provenance.as_ref().unwrap();
    assert_eq!(provenance.backend_name, "coda");
    assert_eq!(provenance.backend_version, "1.2.3");
    assert_eq!(provenance.bridge_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(id(&kept[0].trigger_message_id), message);
    assert_eq!(kept[0].conversation_id, conversation.0.as_bytes());
    assert_eq!(kept[0].client_ts, 1_000_000);
    assert_eq!(kept[0].turn_id, kept[1].turn_id);
    assert_eq!(kept[0].correlation_id, kept[1].correlation_id);
    assert_eq!(turn_of(&kept[1]).0, AgentTurnPhase::Finished);
}

#[test]
fn a_turn_the_agent_starts_has_a_correlation_and_no_trigger() {
    let trail = Trail::new();
    trail.inbound(chat(), Uuid::now_v7());

    trail.turn_started(TurnKey::Owner, None, false, 1);

    let kept = trail.buffered();
    assert_eq!(kept[0].correlation_id.len(), 16);
    assert!(kept[0].trigger_message_id.is_empty());
    assert!(kept[0].conversation_id.is_empty());
}

#[test]
fn a_tool_call_and_a_send_in_the_turn_carry_the_same_ids() {
    let trail = Trail::new();
    let conversation = chat();
    trail.turn_started(TurnKey::Owner, Some(conversation), false, 1);
    let (note, result) = done();

    trail.tool_call(note, &result, 2);

    let kept = trail.buffered();
    assert_eq!(kept[1].turn_id, kept[0].turn_id);
    assert_eq!(kept[1].correlation_id, kept[0].correlation_id);
    assert_eq!(kept[1].conversation_id, conversation.0.as_bytes());
    let stamped = trail.correlation().unwrap();
    assert_eq!(
        stamped.turn_id.unwrap().as_bytes().to_vec(),
        kept[0].turn_id
    );
}

#[test]
fn an_action_outside_any_turn_names_no_turn() {
    let trail = Trail::new();
    let (note, result) = done();

    trail.tool_call(note, &result, 2);

    let kept = trail.buffered();
    assert!(kept[0].turn_id.is_empty() && kept[0].correlation_id.is_empty());
    assert!(trail.correlation().is_none());
}

#[test]
fn a_new_turn_ends_the_one_it_replaces_as_interrupted() {
    let trail = Trail::new();
    trail.turn_started(TurnKey::Owner, None, false, 1);

    trail.turn_started(TurnKey::Owner, None, false, 2);

    let phases: Vec<_> = trail.buffered().iter().map(|a| turn_of(a).0).collect();
    assert_eq!(
        phases,
        [
            AgentTurnPhase::Started,
            AgentTurnPhase::Interrupted,
            AgentTurnPhase::Started
        ]
    );
}

#[test]
fn errors_timeouts_cancels_and_exits_end_the_turn_with_their_phase() {
    let cases = [
        (
            Some("-32603"),
            End::Finished,
            AgentTurnPhase::Failed,
            "-32603",
        ),
        (
            Some("timeout"),
            End::Finished,
            AgentTurnPhase::TimedOut,
            "timeout",
        ),
        (None, End::Cancelled, AgentTurnPhase::Cancelled, ""),
        (None, End::Interrupted, AgentTurnPhase::Interrupted, ""),
        (None, End::Exited, AgentTurnPhase::Failed, "backend_exited"),
    ];
    for (error, end, phase, code) in cases {
        let trail = Trail::new();
        trail.turn_started(TurnKey::Owner, None, false, 1);
        if let Some(error) = error {
            trail.turn_error(TurnKey::Owner, error);
        }

        trail.turn_ended(TurnKey::Owner, end, 2);

        let kept = trail.buffered();
        assert_eq!(turn_of(&kept[1]), (phase, code.to_owned()), "{end:?}");
    }
}

#[test]
fn an_error_message_is_never_recorded_only_a_code() {
    let trail = Trail::new();
    trail.turn_started(TurnKey::Owner, None, false, 1);

    trail.turn_error(TurnKey::Owner, "could not read /home/me/secret.txt");
    trail.turn_ended(TurnKey::Owner, End::Finished, 2);

    assert_eq!(turn_of(&trail.buffered()[1]).1, "backend_error");
}

#[test]
fn the_backend_stopping_ends_every_running_turn_as_failed() {
    let trail = Trail::new();
    trail.turn_started(TurnKey::Owner, None, false, 1);
    trail.turn_started(
        TurnKey::Contact(ConversationId(Uuid::now_v7())),
        None,
        false,
        2,
    );

    trail.all_ended(End::Exited, 3);

    let kept = trail.buffered();
    assert_eq!(kept.len(), 4);
    assert!(
        kept[2..]
            .iter()
            .all(|a| turn_of(a) == (AgentTurnPhase::Failed, "backend_exited".to_owned()))
    );
    assert!(trail.correlation().is_none());
}

#[test]
fn refused_held_and_blocked_actions_keep_their_reason() {
    let trail = Trail::new();
    let action = Action::Outgoing;
    for code in [
        ActionCode::NotAllowedByOwner,
        ActionCode::WaitingForOwner,
        ActionCode::Paused,
    ] {
        trail.tool_call(
            ActionNote::of(&action, None),
            &ActionResult::new(code, "x"),
            1,
        );
    }

    let outcomes: Vec<_> = trail
        .buffered()
        .iter()
        .map(|a| match &a.event {
            Some(Event::ToolCall(call)) => (call.outcome, call.reason.clone()),
            other => panic!("a tool call, got {other:?}"),
        })
        .collect();

    assert_eq!(
        outcomes,
        [
            (
                AgentOutcome::Refused.into(),
                "not_allowed_by_owner".to_owned()
            ),
            (AgentOutcome::Held.into(), "waiting_for_owner".to_owned()),
            (AgentOutcome::Blocked.into(), "paused".to_owned()),
        ]
    );
}

#[test]
fn a_permission_decision_names_the_owner_and_when_it_opened() {
    let trail = Trail::new();
    let owner = UserId(Uuid::now_v7());
    trail.turn_started(TurnKey::Owner, Some(chat()), false, 1);

    trail.permission("permission", Decision::Allowed, Some(owner), 500, 900);
    trail.permission("plan", Decision::Expired, None, 600, 1_000);

    let kept = trail.buffered();
    let Some(Event::Permission(allowed)) = &kept[1].event else {
        panic!("a permission");
    };
    assert_eq!(
        allowed.decision,
        i32::from(AgentPermissionDecision::Allowed)
    );
    assert_eq!(allowed.approver, owner.0.as_bytes());
    assert_eq!(allowed.opened_ts, Some(500_000));
    assert_eq!(kept[1].turn_id, kept[0].turn_id);
    let Some(Event::Permission(expired)) = &kept[2].event else {
        panic!("a permission");
    };
    assert!(expired.approver.is_empty());
    assert_eq!(
        expired.decision,
        i32::from(AgentPermissionDecision::Expired)
    );
}

#[test]
fn a_loop_pause_names_the_chat_it_paused() {
    let trail = Trail::new();
    let paused = chat();

    trail.loop_paused(paused, "turn_limit", 7);

    let kept = trail.buffered();
    assert_eq!(kept[0].conversation_id, paused.0.as_bytes());
    assert!(matches!(&kept[0].event, Some(Event::LoopPaused(p)) if p.reason == "turn_limit"));
}

#[test]
fn a_flood_of_actions_is_bounded() {
    let trail = Trail::new();
    for _ in 0..(buffer::CAPACITY + 10) {
        trail.loop_paused(chat(), "turn_limit", 1);
    }

    assert_eq!(trail.buffered().len(), buffer::CAPACITY);
}

#[test]
fn the_real_text_of_a_coda_version_is_made_a_label_before_it_enters_the_trail() {
    let trail = Trail::new();
    trail.set_backend("Coda CLI", Some("coda (contract 2026-09-1)"));

    trail.turn_started(TurnKey::Owner, None, false, 1);

    let Some(Event::Turn(turn)) = &trail.buffered()[0].event else {
        panic!("a turn");
    };
    let provenance = turn.provenance.as_ref().unwrap();
    assert_eq!(provenance.backend_version, "coda--contract-2026-09-1-");
    let versions = trail.lock().next_batch(true).unwrap().versions.unwrap();
    for text in [
        &versions.backend_name,
        &versions.backend_version,
        &versions.bridge,
        &provenance.bridge_version,
    ] {
        assert!(push_audit::Label::parse(text).is_ok(), "{text}");
    }
}

#[test]
fn a_name_that_is_not_a_label_even_after_cleaning_is_left_out() {
    let trail = Trail::new();
    trail.set_backend(
        &"x".repeat(300),
        Some("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
    );

    let versions = trail.lock().next_batch(true).unwrap().versions.unwrap();

    assert_eq!(versions.backend_name.len(), 128);
    assert_eq!(versions.backend_version, "");
}

#[test]
fn what_coda_reports_as_its_version_is_accepted_as_a_label_by_the_server_check() {
    let reported = serde_json::json!({
        "serverInfo": { "name": "coda", "version": "0.14.2" },
        "contractVersion": "2026-09-1",
    });
    let text = crate::coda::backend::version_text(&reported).unwrap();
    assert_eq!(text, "coda 0.14.2 (contract 2026-09-1)");
    assert!(
        push_audit::Label::parse(&text).is_err(),
        "raw, the server refuses it"
    );
    let trail = Trail::new();

    trail.set_backend("Coda", Some(&text));

    let versions = trail.lock().next_batch(true).unwrap().versions.unwrap();
    assert!(push_audit::Label::parse(&versions.backend_version).is_ok());
    assert_eq!(versions.backend_version, "coda-0.14.2--contract-2026-09-1-");
}
