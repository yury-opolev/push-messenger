//! A contact's texts in a chat of unknown kind, with the echo backend.

use std::time::Duration;

use push_sdk::{ContactState, ConversationId, Event, InboundPolicy, MessageKind, SdkError, UserId};

use crate::core::PRIVATE;
use crate::core::tests::{Harness, settle};
use crate::messenger::{Call, param};

/// The owner hears of lost texts at most once in this time.
const HOUR: Duration = Duration::from_secs(3_600);

/// Longer than the texts wait for a server that answers without the kind.
const GIVEN_UP: Duration = Duration::from_secs(60);

/// The echo agent open to its contacts, one of them, and their direct chat.
async fn started() -> (Harness, UserId, ConversationId) {
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    let chat = h.messenger.conversation_with(alice);
    h.start();
    settle().await;
    (h, alice, chat)
}

/// Everything said in `conversation`, without the notice that the owner reads along.
fn said(h: &Harness, conversation: ConversationId) -> Vec<String> {
    let calls = h.messenger.calls();
    let texts = calls.iter().filter_map(|call| match call {
        Call::SendRich {
            conversation: to,
            body,
            ..
        } if *to == conversation => param(body, "text"),
        Call::SendText {
            conversation: to,
            text,
            ..
        } if *to == conversation => Some(text.clone()),
        _ => None,
    });
    texts
        .filter(|text| !text.starts_with("Chats with "))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn texts_wait_for_the_kind_and_are_answered_once_in_order() {
    let (h, alice, chat) = started().await;
    h.messenger.next_kind(Ok(None));
    h.messenger.says(alice, "one");
    h.messenger.says(alice, "/status");
    h.messenger
        .sends_images(alice, "two", &[("image/png", vec![1])]);
    settle().await;
    assert!(
        said(&h, chat).is_empty(),
        "nothing before the kind is known"
    );
    tokio::time::sleep(GIVEN_UP).await;
    let said = said(&h, chat);
    assert_eq!(said.len(), 3, "{said:?}");
    assert_eq!(said[0], "echo: one");
    assert!(said[1].starts_with("Echo: "), "{said:?}");
    assert!(said[2].starts_with("echo: two"), "{said:?}");
    assert!(h.replies().iter().all(|reply| !reply.contains("@alice")));
}

#[tokio::test(start_paused = true)]
async fn texts_wait_as_long_as_the_server_is_away() {
    let (h, alice, chat) = started().await;
    for _ in 0..20 {
        h.messenger.next_kind(Err(SdkError::Offline));
        h.messenger.next_kind(Err(SdkError::Timeout));
    }
    h.messenger.says(alice, "one");
    tokio::time::sleep(GIVEN_UP).await;
    assert!(said(&h, chat).is_empty());
    tokio::time::sleep(10 * GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: one"]);
}

#[tokio::test(start_paused = true)]
async fn the_owner_alone_hears_of_texts_whose_chat_stays_unknown() {
    let (h, alice, chat) = started().await;
    for _ in 0..7 {
        h.messenger.next_kind(Ok(None));
    }
    h.messenger.says(alice, "a secret");
    h.messenger.says(alice, "another");
    tokio::time::sleep(GIVEN_UP).await;
    assert!(said(&h, chat).is_empty());
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Texts that did not reach Echo: 2 from @alice."));
    assert!(!told[0].contains("secret"));
    // The next text asks again.
    h.messenger.says(alice, "three");
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: three"]);
}

#[tokio::test(start_paused = true)]
async fn a_group_whose_kind_comes_late_reaches_nobody() {
    let (h, alice, _) = started().await;
    let group = h.messenger.add_group();
    h.messenger.next_kind(Ok(None));
    h.messenger.next_kind(Err(SdkError::Disconnected));
    let text = h
        .messenger
        .message(group, alice, MessageKind::Text, "hi all");
    h.messenger.inject(Event::MessageAdded(text));
    tokio::time::sleep(GIVEN_UP).await;
    assert!(said(&h, group).is_empty());
    assert!(said(&h, h.messenger.conversation()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn someone_blocked_while_their_text_waits_does_not_reach_the_agent() {
    let (h, alice, chat) = started().await;
    h.messenger.next_kind(Ok(None));
    h.messenger.says(alice, "one");
    settle().await;
    h.messenger
        .inject(Event::ContactChanged(push_sdk::Contact::new(
            alice,
            ContactState::Blocked,
        )));
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), [PRIVATE]);
}

/// The scripted backend, not started, open to its contacts and one of them.
fn scripted() -> (Harness, UserId) {
    let h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    (h, alice)
}

/// The contacts' texts the scripted backend got, in order.
fn taken(h: &Harness) -> Vec<String> {
    let calls = h.backend.calls().into_iter();
    let texts = calls.filter_map(|call| {
        let (_, text) = call.strip_prefix("contact ")?.split_once(' ')?;
        Some(text.to_owned())
    });
    texts.collect()
}

#[tokio::test(start_paused = true)]
async fn a_backend_takes_a_contacts_texts_one_after_the_other() {
    let (mut h, alice) = scripted();
    let first = h.backend.hold_next_contact();
    h.start();
    settle().await;
    h.messenger.says(alice, "one");
    settle().await;
    h.messenger.says(alice, "two");
    settle().await;
    assert!(taken(&h).is_empty());
    drop(first);
    settle().await;
    assert_eq!(taken(&h), ["one", "two"]);
}

#[tokio::test(start_paused = true)]
async fn a_text_reaches_the_backend_while_it_works_on_the_one_before() {
    let (mut h, alice) = scripted();
    let _turn = h.backend.hold_next_contact_turn();
    h.start();
    settle().await;
    h.messenger.says(alice, "one");
    h.messenger.says(alice, "stop, the other file");
    settle().await;
    assert_eq!(taken(&h), ["one", "stop, the other file"]);
}

#[tokio::test(start_paused = true)]
async fn the_owner_hears_at_once_of_texts_behind_one_the_backend_never_takes() {
    let (mut h, alice) = scripted();
    let _never = h.backend.hold_next_contact();
    h.start();
    settle().await;
    h.messenger.says(alice, "never taken");
    settle().await;
    for number in 0..23 {
        h.messenger.says(alice, &format!("{number}"));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(": 3 from @alice."), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn cards_and_replies_take_no_place_of_the_texts() {
    let (mut h, alice) = scripted();
    let first = h.backend.hold_next_contact();
    h.start();
    settle().await;
    h.messenger.says(alice, "one");
    settle().await;
    let chat = h.messenger.conversation_with(alice);
    for _ in 0..25 {
        let card = h
            .messenger
            .message(chat, alice, MessageKind::Rich, "a card");
        h.messenger.inject(Event::MessageAdded(card));
    }
    h.messenger.says(alice, "two");
    settle().await;
    drop(first);
    settle().await;
    assert_eq!(taken(&h), ["one", "two"]);
}

#[tokio::test(start_paused = true)]
async fn an_open_question_takes_the_texts_that_wait_behind_it() {
    let (h, alice, chat) = started().await;
    for text in ["ask", "blue", "bye"] {
        h.messenger.says(alice, text);
    }
    tokio::time::sleep(GIVEN_UP).await;
    let said = said(&h, chat);
    assert_eq!(
        said[said.len() - 2..],
        ["you chose: Blue", "echo: bye"],
        "{said:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_relationship_that_cannot_be_asked_again_is_not_a_no() {
    let (h, alice, chat) = started().await;
    // The kind comes after the relationship is out of date, and the server is gone again.
    for _ in 0..20 {
        h.messenger.next_kind(Err(SdkError::Offline));
    }
    h.messenger.next_relationship(Ok(ContactState::Accepted));
    for _ in 0..3 {
        h.messenger.next_relationship(Err(SdkError::Offline));
    }
    h.messenger.says(alice, "one");
    h.messenger.says(alice, "two");
    tokio::time::sleep(10 * GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: one", "echo: two"]);
}

#[tokio::test(start_paused = true)]
async fn an_accepted_relationship_out_of_date_is_not_a_yes() {
    let (h, alice, chat) = started().await;
    h.messenger.says(alice, "one");
    tokio::time::sleep(2 * GIVEN_UP).await;
    h.messenger.next_relationship(Err(SdkError::Offline));
    h.messenger.next_relationship(Ok(ContactState::Blocked));
    h.messenger.says(alice, "two");
    settle().await;
    assert_eq!(said(&h, chat), ["echo: one"]);
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: one", PRIVATE]);
}

#[tokio::test(start_paused = true)]
async fn a_new_contacts_text_waits_while_nobody_can_say_who_they_are() {
    let (h, alice, chat) = started().await;
    h.messenger.next_relationship(Err(SdkError::Offline));
    h.messenger.next_relationship(Err(SdkError::Timeout));
    h.messenger.says(alice, "one");
    settle().await;
    assert!(said(&h, chat).is_empty());
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: one"]);
}

#[tokio::test(start_paused = true)]
async fn the_owners_own_agent_waits_while_its_profile_cannot_be_read() {
    let (h, _, _) = started().await;
    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    let own = h.messenger.add_agent("own", h.messenger.owner_id());
    h.messenger.set_contact(own, ContactState::Accepted);
    h.messenger.fail_next_profile(SdkError::Offline);
    h.messenger.says(own, "one");
    tokio::time::sleep(GIVEN_UP).await;
    let chat = h.messenger.conversation_with(own);
    assert_eq!(said(&h, chat), ["echo: one"]);
}

#[tokio::test(start_paused = true)]
async fn the_owner_is_not_held_up_by_a_waiting_contact() {
    let (h, alice, chat) = started().await;
    h.messenger.delay_answers(Duration::from_secs(20));
    h.messenger.says(alice, "one");
    settle().await;
    h.messenger.owner_says("hello");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let edits = h.messenger.edits();
    assert!(edits.iter().any(|(_, body)| body.contains("echo: hello")));
    tokio::time::sleep(2 * GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: one"]);
}

/// The server is away for the next `count` questions about a chat.
fn away(h: &Harness, count: usize) {
    for _ in 0..count {
        h.messenger.next_kind(Err(SdkError::Offline));
    }
}

#[tokio::test(start_paused = true)]
async fn a_contact_has_few_texts_waiting_and_the_owner_hears_of_the_rest() {
    let (h, alice, chat) = started().await;
    away(&h, 5);
    for number in 0..25 {
        h.messenger.says(alice, &format!("{number}"));
    }
    tokio::time::sleep(GIVEN_UP).await;
    let answers: Vec<String> = (0..20).map(|number| format!("echo: {number}")).collect();
    assert_eq!(said(&h, chat), answers);
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(": 5 from @alice."), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn long_texts_fill_the_room_sooner() {
    let (h, alice, chat) = started().await;
    away(&h, 5);
    let long = "x".repeat(100 * 1024);
    for _ in 0..3 {
        h.messenger.says(alice, &long);
    }
    tokio::time::sleep(GIVEN_UP).await;
    let starts = said(&h, chat);
    let starts = starts.iter().filter(|text| text.starts_with("echo: "));
    assert_eq!(starts.count(), 2);
    let told = said(&h, h.messenger.conversation());
    assert!(told[0].contains(": 1 from @alice."), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn all_contacts_together_have_room_for_few_texts_too() {
    let (h, _, _) = started().await;
    away(&h, 100);
    let mut chats = Vec::new();
    for number in 0..11 {
        let user = h.messenger.add_user(&format!("user-{number}"), false);
        h.messenger.set_contact(user, ContactState::Accepted);
        chats.push(h.messenger.conversation_with(user));
        for _ in 0..20 {
            h.messenger.says(user, "hi");
        }
    }
    tokio::time::sleep(10 * GIVEN_UP).await;
    let answered: usize = chats.iter().map(|chat| said(&h, *chat).len()).sum();
    assert_eq!(answered, 200);
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(": 20 from @user-10."), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn the_owner_hears_of_lost_texts_once_an_hour() {
    let (h, alice, _) = started().await;
    let bob = h.messenger.add_user("bob", false);
    h.messenger.set_contact(bob, ContactState::Accepted);
    for (user, wait) in [(alice, GIVEN_UP), (alice, GIVEN_UP), (bob, GIVEN_UP)] {
        for _ in 0..7 {
            h.messenger.next_kind(Ok(None));
        }
        h.messenger.says(user, "one");
        tokio::time::sleep(wait).await;
    }
    let owner = h.messenger.conversation();
    assert_eq!(said(&h, owner).len(), 1);
    tokio::time::sleep(HOUR).await;
    let told = said(&h, owner);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("1 from @alice"), "{told:?}");
    assert!(told[1].contains("1 from @bob"), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn the_owner_does_not_hear_of_contacts_the_policy_keeps_out() {
    let (h, alice, chat) = started().await;
    h.messenger.change_inbound(InboundPolicy::OwnerOnly);
    for _ in 0..7 {
        h.messenger.next_kind(Ok(None));
    }
    h.messenger.says(alice, "one");
    tokio::time::sleep(GIVEN_UP).await;
    assert!(said(&h, chat).is_empty());
    assert!(said(&h, h.messenger.conversation()).is_empty());
    h.messenger.says(alice, "two");
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), [PRIVATE]);
}

#[tokio::test(start_paused = true)]
async fn a_text_deleted_or_edited_while_it_waits_is_not_answered_as_written() {
    let (h, alice, chat) = started().await;
    away(&h, 3);
    let mut deleted = h.messenger.says(alice, "one");
    let mut edited = h.messenger.says(alice, "two");
    settle().await;
    (deleted.deleted, deleted.body) = (true, None);
    h.messenger.inject(Event::MessageDeleted(deleted));
    edited.body = Some("three".to_owned());
    h.messenger.inject(Event::MessageEdited(edited));
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(said(&h, chat), ["echo: three"]);
}

#[tokio::test(start_paused = true)]
async fn the_bridge_does_not_stop_later_for_a_waiting_text() {
    let (mut h, alice, _) = started().await;
    away(&h, 1_000);
    h.messenger.says(alice, "one");
    settle().await;
    h.stop().await.unwrap();
    settle().await;
    let held = std::sync::Arc::strong_count(&h.messenger);
    assert_eq!(held, 1, "nothing asks for the text any more");
}

#[tokio::test(start_paused = true)]
async fn only_what_still_waits_is_noted_for_the_next_run() {
    let (mut h, alice, chat) = started().await;
    let bob = h.messenger.add_user("bob", false);
    h.messenger.set_contact(bob, ContactState::Accepted);
    for _ in 0..7 {
        h.messenger.next_kind(Ok(None));
    }
    h.messenger.says(alice, "one");
    settle().await;
    assert!(noted(&h).is_empty(), "no write for a short wait");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(noted(&h).contains(&chat.to_string()), "also for a kill");
    // Given up: nobody asks about it again.
    tokio::time::sleep(GIVEN_UP).await;
    away(&h, 1_000);
    let first = h.messenger.says(bob, "two");
    let last = h.messenger.says(bob, "three");
    settle().await;
    h.stop().await.unwrap();
    let with_bob = h.messenger.conversation_with(bob);
    assert_eq!(noted(&h), [with_bob.to_string()]);
    let mark = h.state.get().unhandled.waiting[&with_bob.to_string()];
    assert_eq!(mark, range(&first, &last));
}

/// The chats noted for the next run.
fn noted(h: &Harness) -> Vec<String> {
    h.state.get().unhandled.waiting.into_keys().collect()
}

#[tokio::test(start_paused = true)]
async fn a_note_that_could_not_be_written_is_written_later() {
    let (h, alice, chat) = started().await;
    let file = h.root.parent().unwrap().join("state.json");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir(&file).unwrap();
    away(&h, 1_000);
    h.messenger.says(alice, "one");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(noted(&h).is_empty());
    std::fs::remove_dir(&file).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(noted(&h), [chat.to_string()]);
}

/// What `state.json` notes for the texts from `first` to `last`.
fn range(first: &push_sdk::Message, last: &push_sdk::Message) -> (i64, i64) {
    (first.seq.unwrap(), last.seq.unwrap())
}

/// An earlier run ended while the texts from `first` to `last` waited.
fn note(h: &Harness, first: &push_sdk::Message, last: &push_sdk::Message) {
    let chat = first.conversation_id.to_string();
    let range = range(first, last);
    h.state
        .update(|state| state.unhandled.waiting.insert(chat, range))
        .unwrap();
}

/// A text of `sender` that an earlier run left, stored `minutes` ago.
fn left(h: &Harness, sender: UserId, text: &str, minutes: i64) -> push_sdk::Message {
    let chat = h.messenger.conversation_with(sender);
    let mut message = h.messenger.message(chat, sender, MessageKind::Text, text);
    message.server_ts = message.server_ts.map(|now| now - minutes * 60_000_000);
    h.messenger.keep_in_history(message.clone());
    message
}

/// Texts from before, during and after the time the bridge is down. The server delivers
/// all but the first again, and has them all in its history.
async fn restarted(history_first: bool) {
    let (mut h, alice) = scripted();
    left(&h, alice, "handled", 3);
    let old = left(&h, alice, "too old", 11);
    let before = left(&h, alice, "before", 9);
    let last = left(&h, alice, "last before", 8);
    note(&h, &old, &last);
    let during = left(&h, alice, "during", 12);
    let start = h.backend.hold_next_start();
    if !history_first {
        h.messenger.delay_answers(Duration::from_secs(5));
    }
    h.start();
    for text in [before, last, during] {
        h.messenger.inject(Event::MessageAdded(text));
    }
    settle().await;
    drop(start);
    settle().await;
    let after = left(&h, alice, "after", 0);
    h.messenger.inject(Event::MessageAdded(after));
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(taken(&h), ["before", "last before", "during", "after"]);
    assert!(noted(&h).is_empty());
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(": 1 from @alice."), "{told:?}");
}

#[tokio::test(start_paused = true)]
async fn after_a_restart_each_text_is_answered_once_when_the_history_is_first() {
    restarted(true).await;
}

#[tokio::test(start_paused = true)]
async fn after_a_restart_each_text_is_answered_once_when_the_delivery_is_first() {
    restarted(false).await;
}

#[tokio::test(start_paused = true)]
async fn what_the_next_run_reads_passes_the_filters_of_new_texts() {
    let (mut h, alice) = scripted();
    let refusal = left(&h, alice, PRIVATE, 1);
    left(&h, alice, PRIVATE, 20);
    let chat = refusal.conversation_id;
    let mut nobody = h
        .messenger
        .message(chat, alice, MessageKind::Text, "a notice");
    nobody.sender_id = UserId(uuid::Uuid::nil());
    h.messenger.keep_in_history(nobody);
    let last = left(&h, alice, "one", 1);
    note(&h, &refusal, &last);
    h.start();
    tokio::time::sleep(GIVEN_UP).await;
    assert_eq!(taken(&h), ["one"]);
    assert!(said(&h, chat).is_empty());
    assert!(said(&h, h.messenger.conversation()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_owner_does_not_hear_the_names_of_strangers_or_of_a_group() {
    let (mut h, alice) = scripted();
    let mallory = h.messenger.add_user("mallory", false);
    let old = left(&h, mallory, "too old", 11);
    note(&h, &old, &old);
    let group = h.messenger.add_group();
    let mut there = left(&h, alice, "too old", 11);
    there.conversation_id = group;
    h.messenger.keep_in_history(there.clone());
    note(&h, &there, &there);
    h.start();
    tokio::time::sleep(GIVEN_UP).await;
    assert!(said(&h, h.messenger.conversation()).is_empty());
    // Nobody can say yet who writes, and there is no room for all.
    for _ in 0..3 {
        h.messenger.next_relationship(Err(SdkError::Offline));
    }
    tokio::time::sleep(GIVEN_UP).await;
    for _ in 0..22 {
        h.messenger.says(mallory, "hi");
    }
    tokio::time::sleep(GIVEN_UP).await;
    let told = said(&h, h.messenger.conversation());
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(": 2 from others."), "{told:?}");
}
