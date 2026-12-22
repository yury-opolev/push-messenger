//! When the bridge marks what a person wrote as read: once the agent takes it up or the
//! bridge answers it, and never past a text that still waits.

use std::time::Duration;

use push_sdk::{ContactState, ConversationId, InboundPolicy, Message, MessageKind, UserId};

use super::tests::{Harness, settle};
use crate::backend::{Capability, ErrorKind, TurnSource};
use crate::messenger::server_error;
use crate::test_backend::error;

/// A running agent, open to its contacts.
async fn started() -> Harness {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    h.backend.wait_for("start", 1).await;
    settle().await;
    h
}

fn contact(h: &Harness) -> UserId {
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    alice
}

/// The position marked last in `conversation`.
fn read_to(h: &Harness, conversation: ConversationId) -> Option<i64> {
    let reads = h.messenger.reads();
    let mut here = reads.iter().filter(|(to, _)| *to == conversation);
    here.next_back().map(|(_, seq)| *seq)
}

fn owner_read_to(h: &Harness) -> Option<i64> {
    read_to(h, h.messenger.conversation())
}

async fn owner_says(h: &Harness, text: &str) -> Message {
    let message = h.messenger.owner_says(text);
    settle().await;
    message
}

async fn says(h: &Harness, sender: UserId, text: &str) -> Message {
    let message = h.messenger.says(sender, text);
    settle().await;
    message
}

async fn turn_starts(h: &Harness) {
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
}

async fn turn_ends(h: &Harness) {
    h.backend.turn_ended(false);
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_text_the_agent_takes_is_read() {
    let h = started().await;
    let text = owner_says(&h, "hi").await;
    assert_eq!(owner_read_to(&h), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_text_is_read_when_its_turn_starts_not_when_it_ends() {
    let mut h = Harness::echo(300);
    h.start();
    settle().await;
    // The echo agent's turn stays open until its question is answered.
    let text = owner_says(&h, "ask").await;
    assert_eq!(h.cards().len(), 1);
    assert_eq!(owner_read_to(&h), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_text_to_the_echo_agent_is_read() {
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    let alice = contact(&h);
    let text = says(&h, alice, "hi").await;
    assert_eq!(read_to(&h, text.conversation_id), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_text_steered_into_a_turn_is_read() {
    let h = started().await;
    h.backend.set_capabilities([Capability::Steer]);
    owner_says(&h, "one").await;
    turn_starts(&h).await;
    let during = owner_says(&h, "two").await;
    assert_eq!(owner_read_to(&h), during.seq);
}

#[tokio::test(start_paused = true)]
async fn a_text_that_waits_for_the_turn_is_not_read() {
    let h = started().await;
    h.backend.set_capabilities([]);
    let first = owner_says(&h, "one").await;
    turn_starts(&h).await;
    let during = owner_says(&h, "two").await;
    assert_eq!(owner_read_to(&h), first.seq);
    turn_ends(&h).await;
    assert_eq!(owner_read_to(&h), during.seq);
}

#[tokio::test(start_paused = true)]
async fn a_command_is_read_but_never_past_the_texts_that_wait() {
    let h = started().await;
    h.backend.set_capabilities([]);
    let first = owner_says(&h, "one").await;
    turn_starts(&h).await;
    let waiting = owner_says(&h, "two").await;
    owner_says(&h, "three").await;
    let command = owner_says(&h, "/status").await;
    assert!(owner_read_to(&h) >= first.seq);
    assert!(owner_read_to(&h) < waiting.seq);
    turn_ends(&h).await;
    h.backend.wait_for("prompt two\n\nthree", 1).await;
    assert_eq!(owner_read_to(&h), command.seq);
}

#[tokio::test(start_paused = true)]
async fn a_command_on_its_own_is_read() {
    let h = started().await;
    let command = owner_says(&h, "/new").await;
    assert_eq!(owner_read_to(&h), command.seq);
}

#[tokio::test(start_paused = true)]
async fn a_text_for_a_busy_agent_is_read_once_it_is_taken() {
    let h = started().await;
    h.backend.set_capabilities([]);
    h.backend.next_prompt(Err(error("prompt", ErrorKind::Busy)));
    let text = owner_says(&h, "hi").await;
    assert_eq!(owner_read_to(&h), None);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(owner_read_to(&h), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_of_a_stranger_reads_their_text() {
    let h = started().await;
    let mallory = h.messenger.add_user("mallory", false);
    let text = says(&h, mallory, "hi").await;
    assert_eq!(read_to(&h, text.conversation_id), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_text_is_read_when_the_backend_takes_it() {
    let h = started().await;
    let alice = contact(&h);
    let take = h.backend.hold_next_contact();
    let first = says(&h, alice, "one").await;
    let second = says(&h, alice, "two").await;
    assert_eq!(read_to(&h, first.conversation_id), None);
    drop(take);
    settle().await;
    assert_eq!(read_to(&h, first.conversation_id), second.seq);
}

#[tokio::test(start_paused = true)]
async fn a_text_held_back_while_approvals_are_off_is_not_read() {
    let h = started().await;
    let alice = contact(&h);
    let first = says(&h, alice, "one").await;
    owner_says(&h, "/mode bypass").await;
    let card = h.card(1).await;
    h.messenger.answer(card, &["approve"]);
    settle().await;
    says(&h, alice, "held").await;
    assert_eq!(read_to(&h, first.conversation_id), first.seq);
    assert_eq!(h.count(&format!("contact {alice} held")), 0);
    owner_says(&h, "/mode default").await;
    let later = says(&h, alice, "later").await;
    assert_eq!(read_to(&h, first.conversation_id), later.seq);
}

/// A run ends while a contact's text waits; the next run reads it only once it is taken.
#[tokio::test(start_paused = true)]
async fn after_a_restart_a_waiting_text_is_read_only_once_it_is_taken() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = contact(&h);
    let chat = h.messenger.conversation_with(alice);
    let waiting = h
        .messenger
        .message(chat, alice, MessageKind::Text, "before");
    h.messenger.keep_in_history(waiting.clone());
    let range = (waiting.seq.unwrap(), waiting.seq.unwrap());
    h.state
        .update(|state| state.unhandled.waiting.insert(chat.to_string(), range))
        .unwrap();
    let take = h.backend.hold_next_contact();
    h.start();
    settle().await;
    assert_eq!(read_to(&h, chat), None);
    drop(take);
    settle().await;
    assert_eq!(h.count(&format!("contact {alice} before")), 1);
    assert_eq!(read_to(&h, chat), waiting.seq);
}

#[tokio::test(start_paused = true)]
async fn an_owner_text_still_waiting_when_the_bridge_stops_is_not_read() {
    let mut h = started().await;
    h.backend.set_capabilities([]);
    let first = owner_says(&h, "one").await;
    turn_starts(&h).await;
    owner_says(&h, "two").await;
    h.stop().await.unwrap();
    assert_eq!(owner_read_to(&h), first.seq);
}

#[tokio::test(start_paused = true)]
async fn a_failing_mark_read_does_not_stop_the_turn() {
    let h = started().await;
    h.messenger
        .fail_next("mark_read", server_error("unavailable"));
    owner_says(&h, "one").await;
    h.backend.wait_for("prompt one", 1).await;
    assert_eq!(owner_read_to(&h), None);
    let next = owner_says(&h, "two").await;
    h.backend.wait_for("prompt two", 1).await;
    assert_eq!(owner_read_to(&h), next.seq);
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_may_be_a_contact_s_does_not_read_the_owner_s_text() {
    let h = started().await;
    let alice = contact(&h);
    let take = h.backend.hold_next_contact();
    says(&h, alice, "one").await;
    let answer = h.backend.hold_next_prompt();
    let text = owner_says(&h, "hi").await;
    turn_starts(&h).await;
    assert_eq!(owner_read_to(&h), None);
    drop((take, answer));
    settle().await;
    assert_eq!(owner_read_to(&h), text.seq);
}

#[tokio::test(start_paused = true)]
async fn a_command_does_not_read_past_images_that_still_download() {
    let h = started().await;
    h.backend.set_accepts_images(true);
    let download = h.messenger.hold_next_download();
    let picture = h
        .messenger
        .owner_sends_images("look", &[("image/png", b"\x89PNG\r\n\x1a\n".to_vec())]);
    let command = owner_says(&h, "/status").await;
    assert!(owner_read_to(&h) < picture.seq);
    drop(download);
    settle().await;
    assert_eq!(owner_read_to(&h), command.seq);
}

/// The second text meets a busy agent while the first one's prompt is still out.
#[tokio::test(start_paused = true)]
async fn a_text_sent_right_after_another_is_not_read_with_its_turn() {
    let h = started().await;
    h.backend.set_capabilities([]);
    let answer = h.backend.hold_next_prompt();
    let first = owner_says(&h, "one").await;
    h.backend.next_prompt(Err(error("prompt", ErrorKind::Busy)));
    let second = owner_says(&h, "two").await;
    turn_starts(&h).await;
    assert!(owner_read_to(&h) >= first.seq);
    assert!(owner_read_to(&h) < second.seq);
    drop(answer);
}
