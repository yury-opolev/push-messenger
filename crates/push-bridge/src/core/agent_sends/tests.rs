//! What the backend and the owner hear about messages the server refused, or has not
//! confirmed yet.

use std::time::Duration;

use push_proto::v1::agent_action::Event as TrailEvent;
use push_sdk::agent_actions::{AgentAction, AgentToolCall};
use push_sdk::{
    ClientMsgId, ConnectionState, ContactState, ConversationId, InboundPolicy, OutgoingAction,
    OutgoingKind, OutgoingState, SdkError, UserId,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::super::tests::{Harness, permission, settle};
use super::{AgentSends, Fate, KEPT, Open, Queued, SentTo, Waiter};
use crate::actions::{Action, ActionRequest, ActionResult, Target};
use crate::backend::{BackendEvent, ContactId, TurnSource};
use crate::messenger::{Messenger, server_error};
use crate::trail::TrailLink;

const LIMIT_TOLD: &str = "Not sent: too many messages between agents in this chat. It is not \
    queued. Try again in 90 seconds, not before. If it is not needed, end your turn.";
const LIMIT_NOTE: &str = "Too many messages between me and @helper. Some were not sent. \
    Sending works again in 2 minutes.";
const LIMIT_LINE: &str = "[Your last message in this chat was not delivered: too many messages \
    between agents in this chat. It is not queued.]";

type Answer = oneshot::Receiver<ActionResult>;

/// The server's limit for a chat between agents: final, with the wait.
fn limited(retry_after_s: Option<u32>) -> SdkError {
    SdkError::Server {
        code: "rate_limited".into(),
        message: "too many messages".into(),
        retryable: false,
        retry_after_s,
        action_id: None,
    }
}

fn message(to: &str, text: &str) -> Action {
    Action::SendMessage {
        to: to.parse().unwrap(),
        text: text.into(),
    }
}

fn file(to: Target) -> Action {
    Action::SendFile {
        path: "out.log".into(),
        caption: None,
        to,
    }
}

/// The backend calls a tool.
fn call(h: &Harness, action: Action) -> Answer {
    let (request, result) = ActionRequest::new(action);
    h.backend.emit(BackendEvent::Action(request));
    result
}

async fn act(h: &Harness, action: Action) -> ActionResult {
    let answer = tokio::time::timeout(Duration::from_secs(60), call(h, action));
    answer.await.expect("answered in time").expect("an answer")
}

/// A bridge that takes contacts, and the agent @helper, a contact who has written "hi".
async fn with_helper() -> (Harness, UserId) {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    let helper = h.messenger.add_user("helper", true);
    h.messenger.set_contact(helper, ContactState::Accepted);
    h.messenger.says(helper, "hi");
    h.backend.wait_for("contact", 1).await;
    settle().await;
    (h, helper)
}

/// The backend's normal answer to a contact.
async fn answers(h: &Harness, contact: UserId, text: &str) {
    h.backend.emit(BackendEvent::ContactReply {
        contact: ContactId(contact.to_string()),
        text: text.into(),
    });
    settle().await;
}

/// `contact` writes again; the line the backend gets with it.
async fn next_line(h: &Harness, contact: UserId) -> Option<String> {
    let heard = h.backend.contact_infos().len();
    h.messenger.says(contact, "next");
    h.backend.wait_for("contact", heard + 1).await;
    h.backend.contact_infos().pop().unwrap().undelivered
}

fn notes(h: &Harness, text: &str) -> usize {
    let replies = h.replies();
    replies.iter().filter(|reply| reply.contains(text)).count()
}

fn tool_calls(h: &Harness) -> Vec<(AgentAction, AgentToolCall)> {
    let kept = h.messenger.trail().buffered().into_iter();
    kept.filter_map(|action| match action.event.clone() {
        Some(TrailEvent::ToolCall(call)) => Some((action, call)),
        _ => None,
    })
    .collect()
}

#[tokio::test(start_paused = true)]
async fn the_limit_between_agents_reaches_the_tool_with_the_wait() {
    let (h, _) = with_helper().await;
    h.messenger.fail_next("text", limited(Some(90)));
    let result = act(&h, message("@helper", "one more")).await;
    assert_eq!(result.code.as_str(), "rate_limited");
    assert_eq!(result.detail, LIMIT_TOLD);
    assert_eq!(result.retry_after_s, Some(90));
    settle().await;
    assert_eq!(h.messenger.texts().len(), 1, "it is not sent again");
    assert_eq!(notes(&h, LIMIT_NOTE), 1, "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn the_limit_without_a_wait_says_later() {
    let (h, _) = with_helper().await;
    h.messenger.fail_next("text", limited(None));
    let result = act(&h, message("@helper", "one more")).await;
    assert!(result.detail.contains("Try again later."), "{result:?}");
    assert_eq!(notes(&h, "Sending works again later."), 1);
}

#[tokio::test(start_paused = true)]
async fn any_other_refusal_reaches_the_tool_with_its_reason() {
    let (h, _) = with_helper().await;
    let before = h.replies().len();
    h.messenger.fail_next("text", server_error("not_contact"));
    let result = act(&h, message("@helper", "hello")).await;
    assert_eq!(result.code.as_str(), "not_contact");
    assert_eq!(
        result.detail,
        "Not sent: not_contact: not contact. It is not queued."
    );
    settle().await;
    assert_eq!(h.replies().len(), before, "the agent knows it");
}

#[tokio::test(start_paused = true)]
async fn the_owner_hears_of_the_limit_once_until_a_message_goes_through() {
    let (h, _) = with_helper().await;
    let refused = async || {
        h.messenger.fail_next("text", limited(Some(90)));
        act(&h, message("@helper", "again")).await;
        settle().await;
        notes(&h, LIMIT_NOTE)
    };
    assert_eq!(refused().await, 1);
    tokio::time::sleep(Duration::from_secs(3601)).await;
    assert_eq!(refused().await, 1, "nothing went through");
    act(&h, message("@helper", "ok")).await;
    assert_eq!(refused().await, 2);
}

#[tokio::test(start_paused = true)]
async fn a_chat_at_the_limit_gives_one_note_an_hour() {
    let (h, _) = with_helper().await;
    for _ in 0..10 {
        h.messenger.fail_next("text", limited(Some(90)));
        act(&h, message("@helper", "again")).await;
        act(&h, message("@helper", "ok")).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
    assert_eq!(notes(&h, LIMIT_NOTE), 1);
    h.messenger.fail_next("text", server_error("blocked"));
    h.messenger.hold_outcomes();
    act(&h, message("@helper", "again")).await;
    h.messenger.release_outcomes();
    settle().await;
    assert_eq!(notes(&h, "was not delivered: "), 1, "another reason");
}

#[tokio::test(start_paused = true)]
async fn a_message_not_confirmed_in_ten_seconds_is_queued_and_not_called_sent() {
    let (h, _) = with_helper().await;
    h.messenger.hold_outcomes();
    let asked = Instant::now();
    let result = act(&h, message("@helper", "hello")).await;
    let waited = asked.elapsed();
    assert_eq!(result.code.as_str(), "queued");
    assert!(
        result.detail.starts_with("Queued, not confirmed yet"),
        "{result:?}"
    );
    assert!(result.detail.contains("Do not send it again"), "{result:?}");
    assert!(waited <= Duration::from_secs(10), "{waited:?}");
    assert!(waited >= Duration::from_secs(9), "{waited:?}");
    // It goes through later: nobody is told anything.
    let before = h.replies().len();
    h.messenger.release_outcome();
    settle().await;
    assert_eq!(h.replies().len(), before);
    assert_eq!(tool_calls(&h).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_wait_holds_up_nothing_else() {
    let (h, helper) = with_helper().await;
    let carol = h.messenger.add_user("carol", true);
    h.messenger.set_contact(carol, ContactState::Accepted);
    h.messenger.hold_outcomes();
    let mut waiting = call(&h, message("@helper", "hello"));
    settle().await;
    h.messenger.owner_says("/status");
    h.messenger.says(helper, "are you there?");
    h.messenger.says(carol, "hi");
    let asked = h.backend.request(permission());
    settle().await;
    assert_eq!(h.backend.contact_infos().len(), 3);
    assert_eq!(h.cards().len(), 1);
    assert!(notes(&h, "Folder") + notes(&h, "folder") > 0);
    assert!(waiting.try_recv().is_err(), "still waiting");
    drop(asked);
    h.messenger.release_outcome();
    settle().await;
    assert_eq!(waiting.await.unwrap().code.as_str(), "done");
}

#[tokio::test(start_paused = true)]
async fn many_sends_at_once_each_get_their_own_outcome() {
    let (h, _) = with_helper().await;
    h.messenger.hold_outcomes();
    for number in 0..100 {
        if number % 2 == 1 {
            h.messenger.fail_next("text", limited(Some(90)));
        } else {
            h.messenger.fail_next("text", server_error("blocked"));
        }
    }
    let calls: Vec<Answer> = (0..100)
        .map(|_| call(&h, message("@helper", "hello")))
        .collect();
    settle().await;
    h.messenger.release_outcomes();
    for (number, answer) in calls.into_iter().enumerate() {
        let expected = ["not_contact", "rate_limited"][number % 2];
        assert_eq!(answer.await.unwrap().code.as_str(), expected);
    }
    settle().await;
    assert_eq!(notes(&h, "Too many messages"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_after_the_wait_reaches_the_agent_the_owner_and_the_trail() {
    let (h, helper) = with_helper().await;
    h.messenger.fail_next("text", limited(Some(90)));
    h.messenger.hold_outcomes();
    h.backend.turn_started(TurnSource::Prompt);
    let queued = act(&h, message("@helper", "hello")).await;
    assert_eq!(queued.code.as_str(), "queued");
    h.messenger.release_outcomes();
    settle().await;
    assert_eq!(notes(&h, LIMIT_NOTE), 1);
    let calls = tool_calls(&h);
    let results: Vec<_> = calls
        .iter()
        .map(|(_, c)| c.result_status.as_str())
        .collect();
    assert_eq!(results, ["queued", "rate_limited"]);
    assert_eq!(calls[0].1.action_id, calls[1].1.action_id, "one action");
    assert!(!calls[0].0.turn_id.is_empty());
    assert!(calls[1].0.turn_id.is_empty(), "no turn is running for it");
    assert_eq!(next_line(&h, helper).await.as_deref(), Some(LIMIT_LINE));
    assert_eq!(next_line(&h, helper).await, None, "said once");
}

#[tokio::test(start_paused = true)]
async fn the_trail_has_the_refusal_and_its_chat() {
    let (h, helper) = with_helper().await;
    h.messenger.fail_next("text", limited(Some(90)));
    act(&h, message("@helper", "hello")).await;
    let calls = tool_calls(&h);
    assert_eq!(calls.len(), 1);
    let refused = &calls[0].1;
    assert_eq!(refused.result_status, "rate_limited");
    assert_eq!(refused.reason, "rate_limited");
    let chat = h.messenger.conversation_with(helper);
    assert_eq!(refused.target, chat.0.as_bytes());
}

#[tokio::test(start_paused = true)]
async fn a_refused_answer_is_told_once_and_starts_nothing() {
    let (h, helper) = with_helper().await;
    let prompts = h.backend.calls().len();
    for _ in 0..3 {
        h.messenger.fail_next("text", limited(Some(90)));
        answers(&h, helper, "my answer").await;
    }
    assert_eq!(notes(&h, LIMIT_NOTE), 1);
    assert_eq!(h.messenger.texts().len(), 3, "nothing is sent again");
    assert_eq!(h.backend.calls().len(), prompts, "no new turn");
    assert_eq!(next_line(&h, helper).await.as_deref(), Some(LIMIT_LINE));
    assert_eq!(next_line(&h, helper).await, None);
}

#[tokio::test(start_paused = true)]
async fn a_refused_answer_to_a_person_is_told_with_its_reason() {
    let (h, _) = with_helper().await;
    let bob = h.messenger.add_user("bob", false);
    h.messenger.set_contact(bob, ContactState::Accepted);
    h.messenger.says(bob, "hi");
    h.backend.wait_for("contact", 2).await;
    settle().await;
    h.messenger.fail_next_rich(server_error("blocked"));
    answers(&h, bob, "my answer").await;
    let note = "My last message to @bob was not delivered: blocked: blocked.";
    assert_eq!(notes(&h, note), 1, "{:?}", h.replies());
    answers(&h, bob, "another answer").await;
    let line = next_line(&h, bob).await.unwrap();
    assert!(
        line.starts_with("[An earlier message of yours in this chat was not delivered: blocked"),
        "a later one went through: {line}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_cannot_be_queued_is_told_too() {
    let (h, _) = with_helper().await;
    let bob = h.messenger.add_user("bob", false);
    h.messenger.set_contact(bob, ContactState::Accepted);
    h.messenger.says(bob, "hi");
    h.backend.wait_for("contact", 2).await;
    settle().await;
    h.messenger.fail_next("send_rich", SdkError::Offline);
    answers(&h, bob, "my answer").await;
    assert_eq!(notes(&h, "My last message to @bob was not delivered"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_message_in_pages_is_sent_only_when_each_page_is() {
    let (h, _) = with_helper().await;
    let group = h.messenger.add_group();
    let to = format!("group:{group}");
    let long = "word ".repeat(5000);
    assert_eq!(act(&h, message(&to, &long)).await.code.as_str(), "done");
    let pages = pages_in(&h, group);
    assert!(pages > 1, "{pages}");
    h.messenger.fail_next_rich(limited(Some(90)));
    let result = act(&h, message(&to, &long)).await;
    assert_eq!(result.code.as_str(), "rate_limited");
    let missing = format!("Of {pages} parts, 1 did not go out: part 1 (starts \"word word");
    for expected in [
        "Not all of it was sent: too many messages between agents in this chat. Of",
        &missing,
        &format!("{} arrived: parts 2-{pages}.", pages - 1),
        "Do not send the whole message again. Try again in 90 seconds, not before, and only \
         with what did not go out. If it is not needed, end your turn.",
    ] {
        assert!(result.detail.contains(expected), "{result:?}");
    }
    assert!(!result.detail.contains("Not sent:"), "{result:?}");
    let note = "Too many messages in a group of agents. Some were not sent.";
    assert_eq!(notes(&h, note), 1, "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn a_message_refused_whole_may_be_sent_again_whole() {
    let (h, _) = with_helper().await;
    let to = format!("group:{}", h.messenger.add_group());
    for wait in [80, 90, 85, 70] {
        h.messenger.fail_next_rich(limited(Some(wait)));
    }
    let result = act(&h, message(&to, &long_text(4))).await;
    assert_eq!(result.detail, LIMIT_TOLD, "with the longest wait");
}

#[tokio::test(start_paused = true)]
async fn the_limit_wins_over_the_reason_of_an_earlier_part() {
    let (h, _) = with_helper().await;
    let to = format!("group:{}", h.messenger.add_group());
    let refused = async |errors: Vec<SdkError>| {
        for error in errors {
            h.messenger.fail_next_rich(error);
        }
        act(&h, message(&to, &long_text(4))).await
    };
    let blocked = || server_error("blocked");
    let result = refused(vec![blocked(), limited(Some(90)), blocked()]).await;
    assert_eq!(result.code.as_str(), "rate_limited");
    assert_eq!(result.retry_after_s, Some(90));
    let both = "too many messages between agents in this chat; another part: blocked: blocked.";
    assert!(result.detail.contains(both), "{result:?}");
    assert!(
        result
            .detail
            .contains("Try again in 90 seconds, not before, and only"),
        "{result:?}"
    );
    assert_eq!(notes(&h, "Too many messages in a group of agents."), 1);
    // Also when nothing of it went out, and when the limit came first.
    let whole = vec![limited(Some(90)), blocked(), blocked(), blocked()];
    let result = refused(whole).await;
    assert_eq!(result.code.as_str(), "rate_limited");
    assert!(
        result
            .detail
            .starts_with(&format!("Not sent: {both} It is")),
        "{result:?}"
    );
}

/// A text that goes to a group in `pages` parts, each full of its own word.
fn long_text(pages: usize) -> String {
    let page = |number: usize| format!("page{number} ").repeat(crate::render::TEXT_PAGE / 6 - 10);
    (1..=pages).map(page).collect::<Vec<_>>().join("\n")
}

/// Several parts of a message to a group are refused, one after the wait.
#[tokio::test(start_paused = true)]
async fn refused_parts_are_counted_and_told_once_each() {
    let (h, _) = with_helper().await;
    let group = h.messenger.add_group();
    for _ in 0..3 {
        h.messenger.fail_next_rich(server_error("blocked"));
    }
    h.messenger.hold_outcomes();
    let answer = call(&h, message(&format!("group:{group}"), &long_text(4)));
    settle().await;
    h.messenger.release_outcome();
    h.messenger.release_outcome();
    let told = answer.await.unwrap().detail;
    let pages = pages_in(&h, group);
    assert!(pages >= 4, "{pages}");
    assert!(
        told.contains(&format!("Of {pages} parts, 2 did not go out: parts 1-2 (")),
        "{told}"
    );
    assert!(told.contains("None has arrived."), "{told}");
    assert!(
        told.contains(&format!("{} may still go out: parts 3-{pages}.", pages - 2)),
        "{told}"
    );
    h.messenger.release_outcomes();
    settle().await;
    let note = format!(
        "went out only in part: blocked: blocked. Of {pages} parts, 1 did not go out: part 3."
    );
    assert_eq!(notes(&h, &note), 1, "{:?}", h.replies());
    assert_eq!(notes(&h, "2 did not go out either, as reported before"), 1);
    let results = tool_calls(&h);
    assert_eq!(results.len(), 2, "one record for each time");
    assert_eq!(results[0].1.action_id, results[1].1.action_id);
}

#[tokio::test(start_paused = true)]
async fn parts_that_were_never_tried_are_missing_too() {
    let (h, _) = with_helper().await;
    let group = h.messenger.add_group();
    h.messenger.fail_next("send_rich", SdkError::Offline);
    let whole = act(&h, message(&format!("group:{group}"), &long_text(4))).await;
    assert!(!whole.detail.contains("arrived"), "{whole:?}");
    h.messenger.fail_next("send_rich", SdkError::Offline);
    let whole = act(&h, message("owner", &long_text(4))).await;
    assert_eq!(whole.detail, "the message could not be sent");
}

#[tokio::test(start_paused = true)]
async fn a_queued_message_in_parts_says_how_far_it_is() {
    let (h, _) = with_helper().await;
    let to = format!("group:{}", h.messenger.add_group());
    h.messenger.hold_outcomes();
    let answer = call(&h, message(&to, &long_text(4)));
    settle().await;
    h.messenger.release_outcome();
    let queued = answer.await.unwrap();
    assert_eq!(queued.code.as_str(), "queued");
    assert!(queued.detail.contains("1 of "), "{queued:?}");
}

fn pages_in(h: &Harness, group: ConversationId) -> usize {
    let calls = h.messenger.calls();
    let is_page = |call: &&crate::messenger::Call| matches!(call, crate::messenger::Call::SendRich { conversation, .. } if *conversation == group);
    calls.iter().filter(is_page).count()
}

#[tokio::test(start_paused = true)]
async fn a_part_refused_in_time_is_told_when_the_rest_is_still_on_its_way() {
    let (h, _) = with_helper().await;
    let group = h.messenger.add_group();
    h.messenger.fail_next_rich(limited(Some(90)));
    h.messenger.hold_outcomes();
    let long = "word ".repeat(5000);
    let answer = call(&h, message(&format!("group:{group}"), &long));
    settle().await;
    h.messenger.release_outcome();
    let result = answer.await.unwrap();
    assert_eq!(result.code.as_str(), "rate_limited");
    assert!(
        result.detail.contains("may still go out: parts 2-"),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_file_is_sent_only_when_the_server_took_it() {
    let (h, _) = with_helper().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    let to = || Target::Handle("helper".into());
    h.messenger.fail_next("upload", limited(Some(90)));
    let refused = act(&h, file(to())).await;
    assert_eq!(refused.code.as_str(), "rate_limited");
    assert_eq!(refused.detail, LIMIT_TOLD);
    settle().await;
    assert_eq!(notes(&h, LIMIT_NOTE), 1);
    assert_eq!(
        notes(&h, "A file the agent sent was refused"),
        0,
        "one note"
    );
    let sent = act(&h, file(to())).await;
    assert_eq!(sent.code.as_str(), "done");
    assert_eq!(sent.detail, "the file was sent to @helper");
}

#[tokio::test(start_paused = true)]
async fn a_file_refused_after_the_wait_gives_the_owner_one_note() {
    let (h, helper) = with_helper().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    h.messenger
        .fail_next("upload", server_error("type_not_allowed"));
    h.messenger.hold_outcomes();
    let queued = act(&h, file(Target::Handle("helper".into()))).await;
    assert_eq!(queued.code.as_str(), "queued");
    h.messenger.release_outcome();
    settle().await;
    assert_eq!(notes(&h, "its type is not allowed"), 1);
    assert_eq!(notes(&h, "not delivered"), 0);
    let line = next_line(&h, helper).await.unwrap();
    assert!(line.contains("type_not_allowed"), "{line}");
}

#[tokio::test(start_paused = true)]
async fn messages_to_the_owner_wait_for_the_server_too() {
    let (h, _) = with_helper().await;
    let note = Action::NotifyOwner {
        text: "news".into(),
    };
    h.messenger
        .fail_next_rich(server_error("payload_too_large"));
    assert_eq!(act(&h, note).await.code.as_str(), "failed");
    h.messenger.hold_outcomes();
    h.messenger
        .fail_next_rich(server_error("payload_too_large"));
    let queued = act(&h, message("owner", "hello")).await;
    assert_eq!(queued.code.as_str(), "queued");
    h.messenger.release_outcome();
    settle().await;
    h.messenger.owner_says("well?");
    h.backend.wait_for("prompt", 1).await;
    let prompt = h.backend.calls().pop().unwrap();
    assert!(
        prompt.starts_with("prompt [Your last message in this chat was not delivered: payload"),
        "{prompt}"
    );
    assert!(prompt.ends_with("]\n\nwell?"), "{prompt}");
}

#[tokio::test(start_paused = true)]
async fn a_message_that_waits_for_the_owner_is_no_refusal() {
    let (h, _) = with_helper().await;
    let peer = h.messenger.add_agent("own", h.messenger.owner_id());
    h.messenger.set_contact(peer, ContactState::Accepted);
    let before = h.replies().len();
    let mut waiting = server_error("waiting_for_owner");
    if let SdkError::Server { action_id, .. } = &mut waiting {
        *action_id = Some("a-1".into());
    }
    h.messenger.fail_next("open_direct", waiting.clone());
    let held = act(&h, message("@own", "hello")).await;
    assert_eq!(held.code.as_str(), "waiting_for_owner");
    assert_eq!(held.action_id.as_deref(), Some("a-1"));
    // Also when the server says so about the message itself.
    h.messenger.fail_next("text", waiting);
    let held = act(&h, message("@own", "hello")).await;
    assert_eq!(held.code.as_str(), "waiting_for_owner");
    assert_eq!(held.detail, "waiting for the owner's approval");
    settle().await;
    assert_eq!(h.replies().len(), before);
}

/// The owner allows the chat with `peer`, for which a message is held.
async fn approve(h: &Harness, peer: UserId) {
    let conversation = h.messenger.approve_chat(peer);
    h.messenger
        .inject(push_sdk::Event::OutgoingActionChanged(OutgoingAction {
            action_id: "a-1".into(),
            agent: h.messenger.me(),
            kind: OutgoingKind::Chat,
            target: Some(peer),
            conversation: Some(conversation),
            title: None,
            members: Vec::new(),
            state: OutgoingState::Approved,
            error: None,
            created_at_ms: 0,
            resolved_at_ms: Some(1),
        }));
    settle().await;
}

/// A message to @new is held until the owner allows the chat.
async fn with_held_message() -> (Harness, UserId) {
    let (h, _) = with_helper().await;
    let peer = h.messenger.add_agent("new", h.messenger.owner_id());
    h.messenger.set_contact(peer, ContactState::Accepted);
    let mut waiting = server_error("waiting_for_owner");
    if let SdkError::Server { action_id, .. } = &mut waiting {
        *action_id = Some("a-1".into());
    }
    h.messenger.fail_next("open_direct", waiting);
    act(&h, message("@new", "hello")).await;
    (h, peer)
}

#[tokio::test(start_paused = true)]
async fn an_approved_message_the_server_refuses_is_not_called_sent() {
    let (h, peer) = with_held_message().await;
    h.messenger.fail_next("text", limited(Some(90)));
    approve(&h, peer).await;
    let last = h.replies().pop().unwrap();
    assert_eq!(
        last,
        "Owner approved the chat with @new, but the message was not sent: too many messages \
         between agents in this chat."
    );
    assert_eq!(next_line(&h, peer).await.as_deref(), Some(LIMIT_LINE));
}

#[tokio::test(start_paused = true)]
async fn an_approved_message_not_confirmed_yet_is_called_queued() {
    let (h, peer) = with_held_message().await;
    h.messenger.hold_outcomes();
    approve(&h, peer).await;
    assert_eq!(notes(&h, "Owner approved"), 0, "not known yet");
    tokio::time::sleep(Duration::from_secs(10)).await;
    let last = h.replies().pop().unwrap();
    assert_eq!(
        last,
        "Owner approved: message to @new queued, not confirmed yet."
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_wait_says_that_the_outcome_is_not_known() {
    let (mut h, _) = with_helper().await;
    h.messenger.hold_outcomes();
    let answer = call(&h, message("@helper", "hello"));
    settle().await;
    h.stop().await.unwrap();
    let result = answer.await.unwrap();
    assert_eq!(result.code.as_str(), "unavailable");
    assert!(result.detail.contains("not known"), "{result:?}");
    assert_eq!(tool_calls(&h)[0].1.result_status, "unavailable");
}

/// Another session starts with `command`; its folder is there.
async fn starts_another_session(h: &Harness, command: &str, said: &str) {
    std::fs::create_dir_all(h.work.parent().unwrap().join("other")).unwrap();
    h.messenger.owner_says(command);
    h.reply_containing(said).await;
}

const SESSIONS: [(&str, &str); 3] = [
    ("/new", "New session"),
    ("/cd ../other", "Folder "),
    ("/resume s-7", "Resumed session"),
];

#[tokio::test(start_paused = true)]
async fn another_session_does_not_hear_of_the_old_one_s_messages() {
    for (command, said) in SESSIONS {
        let (h, helper) = with_helper().await;
        h.messenger.fail_next("text", limited(Some(90)));
        answers(&h, helper, "my answer").await;
        starts_another_session(&h, command, said).await;
        assert_eq!(next_line(&h, helper).await, None, "{command}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_after_the_change_of_session_reaches_only_the_owner() {
    for (command, said) in SESSIONS {
        for is_answer in [true, false] {
            let (h, helper) = with_helper().await;
            h.messenger.fail_next("text", server_error("blocked"));
            h.messenger.hold_outcomes();
            let waiting = if is_answer {
                answers(&h, helper, "my answer").await;
                None
            } else {
                Some(call(&h, message("@helper", "hello")))
            };
            settle().await;
            starts_another_session(&h, command, said).await;
            h.messenger.release_outcomes();
            settle().await;
            let note = "My last message to @helper was not delivered: ";
            assert_eq!(notes(&h, note), 1, "{command}");
            assert_eq!(next_line(&h, helper).await, None, "{command}");
            drop(waiting);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_approved_after_a_new_session_gives_it_no_line() {
    let (h, peer) = with_held_message().await;
    starts_another_session(&h, "/new", "New session").await;
    h.messenger.fail_next("text", limited(Some(90)));
    approve(&h, peer).await;
    assert_eq!(notes(&h, "Owner approved the chat with @new, but"), 1);
    assert_eq!(next_line(&h, peer).await, None);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_after_a_stop_reaches_the_owner_and_the_session() {
    let (h, helper) = with_helper().await;
    h.backend.turn_started(TurnSource::Prompt);
    h.messenger.fail_next("text", server_error("blocked"));
    h.messenger.hold_outcomes();
    let _given_up = call(&h, message("@helper", "hello"));
    settle().await;
    h.messenger.owner_says("/stop");
    h.backend.wait_for("interrupt", 1).await;
    h.messenger.release_outcomes();
    settle().await;
    let note = "My last message to @helper was not delivered: ";
    assert_eq!(notes(&h, note), 1, "{:?}", h.replies());
    let line = next_line(&h, helper).await.unwrap();
    assert!(line.contains("blocked"), "{line}");
}

/// The tool call still waits, so it alone hears of the refusal.
#[tokio::test(start_paused = true)]
async fn a_stop_that_fails_gives_up_no_tool_call() {
    let (h, helper) = with_helper().await;
    h.backend.turn_started(TurnSource::Prompt);
    h.messenger.fail_next("text", server_error("blocked"));
    h.messenger.hold_outcomes();
    let waiting = call(&h, message("@helper", "hello"));
    settle().await;
    h.backend.fail_next_interrupt();
    h.messenger.owner_says("/stop");
    h.backend.wait_for("interrupt", 1).await;
    h.messenger.release_outcomes();
    assert!(waiting.await.unwrap().detail.contains("blocked"));
    settle().await;
    assert_eq!(notes(&h, "was not delivered"), 0, "{:?}", h.replies());
    assert_eq!(next_line(&h, helper).await, None);
}

/// The server can decide about a file before the core hears that it is queued.
#[tokio::test(start_paused = true)]
async fn an_outcome_that_comes_first_counts() {
    let (h, _) = with_helper().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    std::fs::write(h.work.join("a.png"), crate::images::tests::png()).unwrap();
    h.messenger.delay_queueing(Duration::from_secs(2));
    let image = Action::SendImage {
        path: "a.png".into(),
        caption: None,
    };
    assert_eq!(act(&h, image).await.code.as_str(), "done");
    let helper = || Target::Handle("helper".into());
    assert_eq!(act(&h, file(helper())).await.code.as_str(), "done");
    h.messenger
        .fail_next("upload", server_error("type_not_allowed"));
    let refused = act(&h, file(helper())).await;
    assert!(refused.detail.contains("type_not_allowed"), "{refused:?}");
    assert_eq!(notes(&h, "its type is not allowed"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_in_the_wait_changes_nothing() {
    let (h, _) = with_helper().await;
    h.messenger.hold_outcomes();
    let mut answer = call(&h, message("@helper", "hello"));
    settle().await;
    for state in [ConnectionState::Connecting, ConnectionState::Connected] {
        h.messenger
            .inject(push_sdk::Event::ConnectionStateChanged(state));
        settle().await;
    }
    assert!(answer.try_recv().is_err(), "still waiting");
    h.messenger.release_outcomes();
    assert_eq!(answer.await.unwrap().code.as_str(), "done");
    assert_eq!(h.messenger.texts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_approved_chat_the_loop_guard_pauses_gets_no_more() {
    let mut h = Harness::named("Test");
    h.options.loop_guard_turns = Some(2);
    h.start();
    settle().await;
    let peer = h.messenger.add_agent("new", h.messenger.owner_id());
    let mut waiting = server_error("waiting_for_owner");
    if let SdkError::Server { action_id, .. } = &mut waiting {
        *action_id = Some("a-1".into());
    }
    h.messenger.gate_chats(waiting);
    for text in ["one", "two", "three", "four"] {
        act(&h, message("@new", text)).await;
    }
    approve(&h, peer).await;
    assert_eq!(h.messenger.texts().len(), 2);
    let note = "Owner approved the chat with @new, but not all of it was sent: the loop guard";
    assert_eq!(notes(&h, note), 1, "{:?}", h.replies());
    let parts = "Of 4 parts, 2 did not go out: parts 3-4. 2 arrived: parts 1-2.";
    assert_eq!(notes(&h, parts), 1, "{:?}", h.replies());
}

/// A message nobody waits for, without an outcome.
fn unanswered(waiter: Waiter) -> Open {
    let mut queued = Queued::new(SentTo::owner(ConversationId::new()), 0);
    queued.parts.add("", Fate::Open(ClientMsgId::new()));
    Open {
        queued,
        waiter,
        deadline: Instant::now(),
    }
}

#[test]
fn only_so_many_messages_without_an_outcome_are_kept() {
    let mut sends = AgentSends::default();
    let what = String::new();
    sends.add(unanswered(Waiter::Owner { what }));
    for _ in 0..KEPT * 2 {
        sends.add(unanswered(Waiter::Nobody(None)));
    }
    assert_eq!(sends.open.len(), KEPT);
    assert!(sends.open[0].is_awaited(), "somebody waits for the oldest");
}
