//! When the bridge marks what a person wrote as read: once the agent takes it up or the
//! bridge answers it, and never past a text that still waits.

use std::time::Duration;

use push_sdk::{ContactState, ConversationId, Event, InboundPolicy, Message, MessageKind, UserId};

use super::placing::saving_tests::{capture, count};
use super::tests::{Harness, exited, settle};
use super::voice_tests::Captured;
use crate::backend::{Capability, ErrorKind, TurnSource};
use crate::messenger::server_error;
use crate::test_backend::error;

/// Long enough for a turn's start to count, and for the state to be written.
const SETTLED: Duration = Duration::from_secs(2);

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
    tokio::time::sleep(SETTLED).await;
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
    tokio::time::sleep(SETTLED).await;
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

/// Alice's chat: one text taken, then one held back while approvals are off.
async fn held_back(h: &Harness) -> (UserId, Message, Message) {
    let alice = contact(h);
    let first = says(h, alice, "one").await;
    owner_says(h, "/mode bypass").await;
    let card = h.card(1).await;
    h.messenger.answer(card, &["approve"]);
    settle().await;
    let held = says(h, alice, "held").await;
    assert_eq!(h.count(&format!("contact {alice} held")), 0);
    (alice, first, held)
}

#[tokio::test(start_paused = true)]
async fn a_text_held_back_while_approvals_are_off_is_never_passed() {
    let h = started().await;
    let (alice, first, held) = held_back(&h).await;
    let chat = first.conversation_id;
    says(&h, alice, "/help").await;
    assert!(read_to(&h, chat) < held.seq);
    owner_says(&h, "/mode default").await;
    says(&h, alice, "later").await;
    assert_eq!(h.count(&format!("contact {alice} later")), 1);
    assert!(read_to(&h, chat) >= first.seq);
    assert!(read_to(&h, chat) < held.seq);
    tokio::time::sleep(SETTLED).await;
    let noted = h.state.get().unhandled.held;
    assert_eq!(noted.get(&chat.to_string()), held.seq.as_ref());
}

#[tokio::test(start_paused = true)]
async fn what_was_held_before_a_restart_is_still_not_passed() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = contact(&h);
    let chat = h.messenger.conversation_with(alice);
    h.state
        .update(|state| state.unhandled.held.insert(chat.to_string(), 1))
        .unwrap();
    // The held text has `seq` 1; the later one comes after it.
    let held = h.messenger.message(chat, alice, MessageKind::Text, "held");
    assert_eq!(held.seq, Some(1));
    h.start();
    settle().await;
    says(&h, alice, "later").await;
    assert_eq!(h.count(&format!("contact {alice} later")), 1);
    assert_eq!(read_to(&h, chat), None);
}

#[tokio::test(start_paused = true)]
async fn a_text_the_backend_had_not_taken_at_the_stop_is_not_passed_later() {
    let mut h = started().await;
    let alice = contact(&h);
    let _take = h.backend.hold_next_contact();
    let text = says(&h, alice, "one").await;
    h.stop().await.unwrap();
    let noted = h.state.get().unhandled.handed;
    assert_eq!(
        noted.get(&text.conversation_id.to_string()),
        text.seq.as_ref()
    );
}

#[tokio::test(start_paused = true)]
async fn texts_left_by_a_run_that_cannot_be_read_are_not_passed() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = contact(&h);
    let chat = h.messenger.conversation_with(alice);
    // Nothing of the noted range is in the history.
    h.state
        .update(|state| state.unhandled.waiting.insert(chat.to_string(), (1, 1)))
        .unwrap();
    h.messenger.message(chat, alice, MessageKind::Text, "gone");
    h.start();
    settle().await;
    says(&h, alice, "later").await;
    assert_eq!(h.count(&format!("contact {alice} later")), 1);
    assert_eq!(read_to(&h, chat), None);
}

#[tokio::test(start_paused = true)]
async fn a_stranger_s_unanswered_text_is_not_passed_by_the_next_refusal() {
    let h = started().await;
    let mallory = h.messenger.add_user("mallory", false);
    let first = says(&h, mallory, "one").await;
    let second = says(&h, mallory, "two").await;
    tokio::time::sleep(Duration::from_secs(3_601)).await;
    says(&h, mallory, "three").await;
    assert!(read_to(&h, first.conversation_id) >= first.seq);
    assert!(read_to(&h, first.conversation_id) < second.seq);
}

/// The next run of a bridge that stopped, with the same state.
async fn next_run(before: &Harness) -> Harness {
    let mut h = Harness::named("Test");
    h.state = before.state.clone();
    h.start();
    h.backend.wait_for("start", 1).await;
    tokio::time::sleep(SETTLED).await;
    h
}

fn said_stopped(h: &Harness) -> Vec<String> {
    let mut replies = h.replies();
    replies.retain(|reply| reply.contains("because the bridge stopped"));
    replies
}

#[tokio::test(start_paused = true)]
async fn after_a_stop_the_owner_hears_how_many_texts_were_not_handled() {
    let mut h = started().await;
    h.backend.set_capabilities([]);
    owner_says(&h, "one").await;
    turn_starts(&h).await;
    owner_says(&h, "two").await;
    let last = owner_says(&h, "three").await;
    h.stop().await.unwrap();

    let mut next = next_run(&h).await;
    assert_eq!(
        said_stopped(&next),
        ["2 texts were not handled because the bridge stopped. Please send them again."]
    );
    assert_eq!(owner_read_to(&next), last.seq);
    assert_eq!(next.count("prompt"), 0);
    next.stop().await.unwrap();

    assert!(said_stopped(&next_run(&next).await).is_empty());
}

/// Without a stop, as after a kill: the waiting texts are noted while they wait.
#[tokio::test(start_paused = true)]
async fn the_owner_s_waiting_texts_are_noted_while_they_wait() {
    let h = started().await;
    h.backend.set_capabilities([]);
    owner_says(&h, "one").await;
    turn_starts(&h).await;
    let waiting = owner_says(&h, "two").await;
    tokio::time::sleep(SETTLED).await;
    let noted = h.state.get().unhandled.owner.expect("noted");
    assert_eq!((Some(noted.first), noted.count), (waiting.seq, 1));
    turn_ends(&h).await;
    tokio::time::sleep(SETTLED).await;
    assert_eq!(h.state.get().unhandled.owner, None);
}

#[tokio::test(start_paused = true)]
async fn a_state_that_cannot_be_written_does_not_stop_the_turn() {
    let h = started().await;
    let file = h.root.parent().unwrap().join("state.json");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir(&file).unwrap();
    owner_says(&h, "one").await;
    tokio::time::sleep(SETTLED).await;
    h.backend.wait_for("prompt one", 1).await;
}

/// Another turn starts while the owner's prompt is out, and the prompt is refused.
#[tokio::test(start_paused = true)]
async fn a_turn_that_was_not_the_owner_s_does_not_read_their_text() {
    let h = started().await;
    h.backend.set_capabilities([]);
    let answer = h.backend.hold_next_prompt();
    h.backend.next_prompt(Err(error("prompt", ErrorKind::Busy)));
    owner_says(&h, "one").await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    drop(answer);
    settle().await;
    assert_eq!(owner_read_to(&h), None);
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

/// "two" waits for the turn of "one" and is sent while the prompt of "one" is still out.
/// The turn of "two" starts before or after that prompt is answered. Then the bridge stops.
async fn queued_text_runs_and_the_bridge_stops(starts_before_the_answer: bool) {
    let mut h = started().await;
    h.backend.set_capabilities([]);
    let one = h.backend.hold_next_prompt();
    owner_says(&h, "one").await;
    turn_starts(&h).await;
    let queued = owner_says(&h, "two").await;
    let two = h.backend.hold_next_prompt();
    turn_ends(&h).await;
    if starts_before_the_answer {
        h.backend.turn_started(TurnSource::Prompt);
        settle().await;
        drop(one);
        tokio::time::sleep(SETTLED).await;
    } else {
        drop(one);
        settle().await;
        turn_starts(&h).await;
    }
    assert_eq!(owner_read_to(&h), queued.seq);
    h.stop().await.unwrap();
    assert_eq!(h.state.get().unhandled.owner, None);
    drop(two);
}

#[tokio::test(start_paused = true)]
async fn a_queued_text_whose_turn_starts_after_the_earlier_answer_is_taken() {
    queued_text_runs_and_the_bridge_stops(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_queued_text_whose_turn_starts_before_the_earlier_answer_is_taken() {
    queued_text_runs_and_the_bridge_stops(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_text_is_taken_once_a_contact_s_text_that_was_out_at_its_turn_s_start_is() {
    let h = started().await;
    let alice = contact(&h);
    let take = h.backend.hold_next_contact();
    says(&h, alice, "one").await;
    let answer = h.backend.hold_next_prompt();
    let text = owner_says(&h, "hi").await;
    turn_starts(&h).await;
    drop(take);
    tokio::time::sleep(SETTLED).await;
    assert_eq!(owner_read_to(&h), text.seq);
    drop(answer);
}

/// The turn started, so the text is the agent's, also before it is marked.
#[tokio::test(start_paused = true)]
async fn a_stop_right_after_the_turn_started_names_no_text() {
    let mut h = started().await;
    let answer = h.backend.hold_next_prompt();
    owner_says(&h, "one").await;
    h.backend.turn_started(TurnSource::Prompt);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(h.state.get().unhandled.owner, None);
    h.stop().await.unwrap();
    assert_eq!(h.state.get().unhandled.owner, None);
    drop(answer);
}

#[tokio::test(start_paused = true)]
async fn an_owner_text_skipped_as_too_old_does_not_hold_the_chat() {
    let mut h = Harness::echo(300);
    h.start();
    settle().await;
    let chat = h.messenger.conversation();
    let owner = h.messenger.owner_id();
    let mut old = h
        .messenger
        .message(chat, owner, MessageKind::Text, "yesterday");
    old.server_ts = old.server_ts.map(|now| now - 86_400_000_000);
    h.messenger.inject(Event::MessageAdded(old));
    settle().await;
    let later = owner_says(&h, "hi").await;
    tokio::time::sleep(SETTLED).await;
    assert_eq!(owner_read_to(&h), later.seq);
    assert!(h.state.get().unhandled.held.is_empty());
}

/// An earlier run noted a text as held, and also as waiting: it is taken after all.
#[tokio::test(start_paused = true)]
async fn a_held_entry_ends_when_the_text_is_handled_after_all() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = contact(&h);
    let chat = h.messenger.conversation_with(alice);
    let text = h.messenger.message(chat, alice, MessageKind::Text, "again");
    h.messenger.keep_in_history(text.clone());
    let seq = text.seq.unwrap();
    h.state
        .update(|state| {
            state.unhandled.held.insert(chat.to_string(), seq);
            let range = (seq, seq);
            state.unhandled.waiting.insert(chat.to_string(), range);
        })
        .unwrap();
    h.start();
    tokio::time::sleep(SETTLED).await;
    assert_eq!(read_to(&h, chat), Some(seq));
    assert!(h.state.get().unhandled.held.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_held_entry_ends_when_the_text_is_deleted() {
    let h = started().await;
    let (_, first, mut held) = held_back(&h).await;
    tokio::time::sleep(SETTLED).await;
    assert!(!h.state.get().unhandled.held.is_empty());
    (held.deleted, held.body) = (true, None);
    h.messenger.inject(Event::MessageDeleted(held));
    tokio::time::sleep(SETTLED).await;
    assert!(h.state.get().unhandled.held.is_empty());
    assert!(read_to(&h, first.conversation_id) >= first.seq);
}

/// The backend exits in a contact's turn: that turn is over, and reads no later text.
#[tokio::test(start_paused = true)]
async fn a_turn_cut_by_an_exit_reads_no_later_text() {
    let h = started().await;
    let alice = contact(&h);
    says(&h, alice, "one").await;
    turn_starts(&h).await;
    h.backend.emit(exited());
    tokio::time::sleep(SETTLED).await;
    let answer = h.backend.hold_next_prompt();
    let text = owner_says(&h, "hi").await;
    tokio::time::sleep(SETTLED).await;
    assert!(owner_read_to(&h) < text.seq);
    assert!(h.state.get().unhandled.owner.is_some());
    drop(answer);
}

#[tokio::test(start_paused = true)]
async fn a_mark_that_keeps_failing_is_logged_once() {
    let captured = Captured::default();
    let _capture = capture(&captured);
    let h = started().await;
    for _ in 0..3 {
        h.messenger
            .fail_next("mark_read", server_error("unavailable"));
    }
    let answer = h.backend.hold_next_prompt();
    let text = owner_says(&h, "hi").await;
    turn_starts(&h).await;
    tokio::time::sleep(SETTLED).await;
    assert_eq!(owner_read_to(&h), text.seq);
    assert_eq!(count(&captured, "mark_read_failed"), 1);
    h.messenger
        .fail_next("mark_read", server_error("unavailable"));
    owner_says(&h, "/help").await;
    assert_eq!(count(&captured, "mark_read_failed"), 2);
    drop(answer);
}
