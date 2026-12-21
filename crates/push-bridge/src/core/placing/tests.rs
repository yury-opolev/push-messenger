//! A contact's texts in a chat of unknown kind, with the echo backend.

use std::time::Duration;

use push_sdk::{ContactState, ConversationId, Event, InboundPolicy, MessageKind, SdkError, UserId};

use crate::core::PRIVATE;
use crate::core::tests::{Harness, settle};
use crate::messenger::{Call, param};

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
    // A command is answered by the core at once, an echo by the backend a little later.
    let mut said = said(&h, chat);
    said.sort();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[0].starts_with("Echo: "), "{said:?}");
    assert_eq!(said[1], "echo: one");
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
    assert!(told[0].starts_with("Texts from @alice that did not reach Echo: 2."));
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
