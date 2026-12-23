//! What the core tells the audit trail, with a [`TestBackend`](crate::test_backend::TestBackend)
//! and a scripted messenger: a prompt becomes a turn with its trigger, the backend's actions
//! and the owner's answers are recorded in it, and the ids reach the messages it sends.

use std::time::Duration;

use push_proto::v1::agent_action::Event;
use push_sdk::agent_actions::{AgentAction, AgentOutcome, AgentPermissionDecision, AgentTurnPhase};
use push_sdk::{ConnectionState, ContactState, Event as MessengerEvent, InboundPolicy, SdkError};
use uuid::Uuid;

use super::super::tests::{Harness, permission, settle};
use crate::actions::{Action, ActionRequest, ActionResult};
use crate::backend::{BackendEvent, TurnSource};
use crate::messenger::server_error;
use crate::trail::TrailLink;

fn kept(h: &Harness) -> Vec<AgentAction> {
    h.messenger.trail().buffered()
}

fn phase(action: &AgentAction) -> AgentTurnPhase {
    let Some(Event::Turn(turn)) = &action.event else {
        panic!("a turn, got {:?}", action.event);
    };
    AgentTurnPhase::try_from(turn.phase).unwrap()
}

fn phases(h: &Harness) -> Vec<AgentTurnPhase> {
    kept(h)
        .iter()
        .filter(|action| matches!(action.event, Some(Event::Turn(_))))
        .map(phase)
        .collect()
}

fn tool_calls(h: &Harness) -> Vec<push_sdk::agent_actions::AgentToolCall> {
    kept(h)
        .into_iter()
        .filter_map(|action| match action.event {
            Some(Event::ToolCall(call)) => Some(call),
            _ => None,
        })
        .collect()
}

fn permissions(h: &Harness) -> Vec<push_sdk::agent_actions::AgentPermission> {
    kept(h)
        .into_iter()
        .filter_map(|action| match action.event {
            Some(Event::Permission(decided)) => Some(decided),
            _ => None,
        })
        .collect()
}

/// The backend asks for `action`; its result.
async fn act(h: &Harness, action: Action) -> ActionResult {
    let (request, result) = ActionRequest::new(action);
    h.backend.emit(BackendEvent::Action(request));
    tokio::time::timeout(Duration::from_secs(60), result)
        .await
        .expect("answered in time")
        .expect("an answer")
}

/// More text than one page holds, so the end of a turn sends a new page.
fn long() -> String {
    "word ".repeat(3000)
}

fn notify() -> Action {
    Action::NotifyOwner {
        text: "done".into(),
    }
}

#[tokio::test(start_paused = true)]
async fn an_owner_prompt_is_a_turn_with_its_trigger_and_the_tool_call_shares_its_ids() {
    let h = Harness::started().await;
    let message = h.messenger.owner_says("please notify me");
    h.backend.wait_for("prompt", 1).await;

    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    let stamped = h.messenger.trail().correlation().expect("a running turn");
    act(&h, notify()).await;
    h.backend.turn_ended(false);
    settle().await;

    let events = kept(&h);
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(phase(&events[0]), AgentTurnPhase::Started);
    assert_eq!(phase(&events[2]), AgentTurnPhase::Finished);
    let trigger = message.message_id.unwrap().0;
    assert_eq!(events[0].trigger_message_id, trigger.as_bytes());
    assert_eq!(
        events[0].conversation_id,
        h.messenger.conversation().0.as_bytes()
    );
    for event in &events {
        assert_eq!(event.turn_id, events[0].turn_id);
        assert_eq!(event.correlation_id, events[0].correlation_id);
    }
    assert_eq!(
        stamped.turn_id.unwrap().as_bytes(),
        events[0].turn_id.as_slice()
    );
    assert_eq!(stamped.trigger_message_id, Some(trigger));
    let call = &tool_calls(&h)[0];
    assert_eq!(call.action, "notify_owner");
    assert_eq!(call.outcome, i32::from(AgentOutcome::Allowed));
    assert!(
        h.messenger.trail().correlation().is_none(),
        "the turn ended"
    );
}

#[tokio::test(start_paused = true)]
async fn the_provenance_names_the_backend_and_the_bridge() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Engine);
    settle().await;

    let Some(Event::Turn(turn)) = kept(&h).remove(0).event else {
        panic!("a turn");
    };

    let provenance = turn.provenance.unwrap();
    assert_eq!(provenance.backend_name, "Test");
    assert_eq!(provenance.bridge_version, env!("CARGO_PKG_VERSION"));
}

#[tokio::test(start_paused = true)]
async fn a_turn_the_engine_starts_has_no_trigger() {
    let h = Harness::started().await;
    h.messenger.owner_says("earlier");
    h.backend.wait_for("prompt", 1).await;
    h.backend.turn_started(TurnSource::Prompt);
    h.backend.turn_ended(false);
    settle().await;

    h.backend.turn_started(TurnSource::Engine);
    settle().await;

    let starts: Vec<_> = kept(&h)
        .into_iter()
        .filter(|a| matches!(&a.event, Some(Event::Turn(t)) if t.phase == i32::from(AgentTurnPhase::Started)))
        .collect();
    assert_eq!(starts.len(), 2);
    assert!(starts[1].trigger_message_id.is_empty());
    assert_ne!(starts[0].correlation_id, starts[1].correlation_id);
}

#[tokio::test(start_paused = true)]
async fn refused_and_held_actions_are_recorded_with_their_reason() {
    let h = Harness::started().await;
    h.messenger.add_user("bob", false);
    let request = || Action::RequestContact {
        handle: "bob".into(),
    };
    h.messenger
        .fail_next("request_contact", server_error("not_allowed_by_owner"));
    act(&h, request()).await;
    h.messenger.fail_next(
        "request_contact",
        SdkError::Server {
            code: "waiting_for_owner".into(),
            message: String::new(),
            retryable: false,
            retry_after_s: None,
            action_id: Some("018f0000-0000-7000-8000-000000000001".into()),
        },
    );
    act(&h, request()).await;

    let calls = tool_calls(&h);

    assert_eq!(
        (calls[0].outcome, calls[0].reason.as_str()),
        (i32::from(AgentOutcome::Refused), "not_allowed_by_owner")
    );
    assert_eq!(
        (calls[1].outcome, calls[1].reason.as_str()),
        (i32::from(AgentOutcome::Held), "waiting_for_owner")
    );
    assert_eq!(
        Uuid::from_slice(&calls[1].action_id).unwrap().to_string(),
        "018f0000-0000-7000-8000-000000000001",
        "the id of the held action matches the server's decision record"
    );
    assert_eq!(calls[0].arguments_json, r#"{"handle":"bob"}"#);
}

#[tokio::test(start_paused = true)]
async fn the_owner_s_answers_and_expiry_are_permission_decisions() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    let allowed = h.backend.request(permission());
    let card = h.card(1).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    h.messenger.answer(card, &["approve"]);
    allowed.await.unwrap();
    let denied = h.backend.request(permission());
    let card = h.card(2).await;
    h.messenger.answer(card, &["reject"]);
    denied.await.unwrap();
    let _expiring = h.backend.request(permission());
    h.card(3).await;
    tokio::time::sleep(crate::cards::CARD_TIMEOUT + Duration::from_secs(1)).await;
    settle().await;

    let decided = permissions(&h);

    let decisions: Vec<i32> = decided.iter().map(|d| d.decision).collect();
    let want = |d: AgentPermissionDecision| i32::from(d);
    assert_eq!(
        decisions,
        [
            want(AgentPermissionDecision::Allowed),
            want(AgentPermissionDecision::Denied),
            want(AgentPermissionDecision::Expired),
        ]
    );
    assert_eq!(decided[0].approver, h.messenger.owner_id().0.as_bytes());
    assert!(decided[2].approver.is_empty());
    assert_eq!(decided[0].request, "permission");
    let opened = decided[0].opened_ts.unwrap();
    let at = kept(&h)
        .iter()
        .find(|a| matches!(a.event, Some(Event::Permission(_))))
        .unwrap()
        .client_ts;
    assert!(
        at - opened >= 5_000_000,
        "it waited five seconds: {opened} {at}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stopped_turn_is_interrupted_and_its_declined_requests_are_denied() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    let answer = h.backend.request(permission());
    h.card(1).await;
    h.messenger.owner_says("/stop");
    h.backend.wait_for("interrupt", 1).await;
    drop(answer);

    h.backend.turn_ended(true);
    settle().await;

    assert_eq!(
        phases(&h),
        [AgentTurnPhase::Started, AgentTurnPhase::Interrupted]
    );
    let decided = permissions(&h);
    assert_eq!(
        decided[0].decision,
        i32::from(AgentPermissionDecision::Denied)
    );
    assert!(
        decided[0].approver.is_empty(),
        "the system declined, not the owner"
    );
}

#[tokio::test(start_paused = true)]
async fn the_backend_exiting_mid_turn_fails_the_turn() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;

    h.backend.emit(BackendEvent::Exited {
        reason: "gone".into(),
    });
    settle().await;

    let Some(Event::Turn(ended)) = kept(&h).pop().unwrap().event else {
        panic!("a turn");
    };
    assert_eq!(ended.phase, i32::from(AgentTurnPhase::Failed));
    assert_eq!(ended.error, "backend_exited");
    assert!(h.messenger.trail().correlation().is_none());
}

#[tokio::test(start_paused = true)]
async fn an_error_in_the_turn_ends_it_failed_without_the_message() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    h.backend.emit(BackendEvent::Error(
        "could not read /home/me/secret.txt".into(),
    ));
    h.backend.turn_ended(false);
    settle().await;

    let Some(Event::Turn(ended)) = kept(&h).pop().unwrap().event else {
        panic!("a turn");
    };

    assert_eq!(ended.phase, i32::from(AgentTurnPhase::Failed));
    assert_eq!(ended.error, "backend_error");
}

#[tokio::test(start_paused = true)]
async fn the_bridge_stopping_ends_the_turn_interrupted() {
    let mut h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;

    h.stop().await.unwrap();

    assert_eq!(
        phases(&h),
        [AgentTurnPhase::Started, AgentTurnPhase::Interrupted]
    );
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_does_not_end_a_turn() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    h.messenger.inject(MessengerEvent::ConnectionStateChanged(
        ConnectionState::Reconnecting {
            attempt: 1,
            retry_in_ms: 10,
        },
    ));
    h.messenger.inject(MessengerEvent::ConnectionStateChanged(
        ConnectionState::Connected,
    ));
    settle().await;

    assert_eq!(phases(&h), [AgentTurnPhase::Started]);
}

/// The echo agent open to contacts, pausing a chat with an agent after `turns`.
async fn echo(turns: u32) -> Harness {
    let mut h = Harness::echo(300);
    h.options.loop_guard_turns = Some(turns);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    h
}

#[tokio::test(start_paused = true)]
async fn another_agents_message_is_a_turn_that_names_it_as_its_trigger() {
    let h = echo(100).await;
    let peer = h.messenger.add_agent("peer", h.messenger.owner_id());
    h.messenger.set_contact(peer, ContactState::Accepted);
    let chat = h.messenger.conversation_with(peer);

    let message = h.messenger.says(peer, "hello from the other agent");
    h.messenger
        .wait_until("the echo", |_| !h.messenger.texts().is_empty())
        .await;
    settle().await;

    let events = kept(&h);
    assert_eq!(
        phases(&h),
        [AgentTurnPhase::Started, AgentTurnPhase::Finished]
    );
    assert_eq!(
        events[0].trigger_message_id,
        message.message_id.unwrap().0.as_bytes()
    );
    assert_eq!(events[0].conversation_id, chat.0.as_bytes());
    assert_eq!(events[1].turn_id, events[0].turn_id);
}

#[tokio::test(start_paused = true)]
async fn the_loop_guard_pausing_a_chat_is_recorded() {
    let h = echo(2).await;
    let peer = h.messenger.add_agent("peer", h.messenger.owner_id());
    h.messenger.set_contact(peer, ContactState::Accepted);
    let chat = h.messenger.conversation_with(peer);

    h.messenger.says(peer, "one");
    h.messenger.says(peer, "two");
    settle().await;

    let paused: Vec<_> = kept(&h)
        .into_iter()
        .filter(|a| matches!(a.event, Some(Event::LoopPaused(_))))
        .collect();
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].conversation_id, chat.0.as_bytes());
}

#[tokio::test(start_paused = true)]
async fn the_last_page_of_a_turn_is_sent_with_that_turns_ids() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    let ids = h.messenger.trail().correlation().expect("a running turn");
    let sent_before = h.messenger.stamps().len();

    h.backend.text(&long());
    h.backend.turn_ended(false);
    settle().await;

    let stamps = h.messenger.stamps();
    assert!(stamps.len() > sent_before, "a page went out at the end");
    assert_eq!(
        stamps.last().unwrap().as_ref().map(|s| s.turn_id),
        Some(ids.turn_id)
    );
    assert!(h.messenger.trail().correlation().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_a_new_one_cuts_short_sends_its_last_page_with_its_own_ids() {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    let first = h.messenger.trail().correlation().expect("a running turn");
    let sent_before = h.messenger.stamps().len();

    h.backend.text(&long());
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;

    let stamps = h.messenger.stamps();
    assert_eq!(
        stamps[sent_before].as_ref().map(|s| s.turn_id),
        Some(first.turn_id)
    );
    let second = h.messenger.trail().correlation().unwrap();
    assert_ne!(second.turn_id, first.turn_id);
}
