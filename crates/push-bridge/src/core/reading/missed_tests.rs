//! What was written to an attached session while it was offline.

use push_sdk::{ConnectionState, ConversationId, Event, Message, MessageKind, SdkError, UserId};
use serde_json::{Value, json};

use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::{attached_again, attached_again_as, attached_as};
use crate::core::tests::{Harness, settle};

pub(super) fn gate() -> Value {
    json!({ "gatesSessions": true })
}

pub(super) async fn session() -> (Harness, Terminal) {
    attached_as(gate(), |_| {}).await
}

/// The server gets a text while no device of the session is there.
pub(super) fn stores(h: &Harness, sender: UserId, text: &str) -> Message {
    let chat = h.messenger.conversation_with(sender);
    let mut message = h.messenger.message(chat, sender, MessageKind::Text, text);
    if sender != h.messenger.owner_id() {
        message.approvals_off = Some(true);
    }
    h.messenger.keep_in_history(message.clone());
    message
}

/// The next prompt; its turn ends at once.
pub(super) async fn heard(terminal: &mut Terminal) -> String {
    let prompt = terminal.hears().await;
    assert_eq!(prompt["method"], "session/prompt", "{prompt}");
    terminal
        .says(json!({ "id": prompt["id"], "result": { "ok": true } }))
        .await;
    settle().await;
    prompt["params"]["text"].as_str().unwrap().to_owned()
}

pub(super) async fn hears_all(terminal: &mut Terminal, texts: &[&str]) {
    for text in texts {
        let heard = heard(terminal).await;
        assert!(heard.contains(text), "{heard} instead of {text}");
    }
    terminal.hears_nothing().await;
}

pub(super) fn read_to(h: &Harness, chat: ConversationId) -> Option<i64> {
    let reads = h.messenger.reads();
    reads
        .iter()
        .rev()
        .find(|(at, _)| *at == chat)
        .map(|(_, seq)| *seq)
}

#[tokio::test(start_paused = true)]
async fn what_came_while_it_was_offline_is_delivered_in_order_and_once() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    let owner = h.messenger.owner_id();
    for sender in [owner, other] {
        let said = h.messenger.says_stated(sender, "before", false);
        h.messenger.keep_in_history(said);
        assert!(heard(&mut terminal).await.contains("before"));
    }
    settle().await;
    // Days ago.
    let mut old = stores(&h, owner, "one");
    old.server_ts = Some(3_600_000_000);
    h.messenger.change_in_history(old);
    stores(&h, other, "two");
    stores(&h, owner, "three");
    let last = stores(&h, other, "four");

    let (h, mut terminal) = attached_again(&h, gate()).await;
    let mut texts = Vec::new();
    for _ in 0..4 {
        texts.push(heard(&mut terminal).await);
    }
    terminal.hears_nothing().await;
    // In each chat. What the server says about the other session takes a moment.
    let place = |text: &str| {
        texts
            .iter()
            .position(|heard| heard.contains(text))
            .expect(text)
    };
    assert!(
        place("one") < place("three") && place("two") < place("four"),
        "{texts:?}"
    );
    assert_eq!(read_to(&h, last.conversation_id), last.seq);
    // Also after another end without a word.
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    h.messenger.owner_says("five");
    hears_all(&mut terminal, &["five"]).await;
}

/// The facts about the sender are those of every text.
#[tokio::test(start_paused = true)]
async fn a_missed_text_of_a_new_chat_has_its_sender() {
    let (h, _terminal) = session().await;
    settle().await;
    let other = h.messenger.add_session("s-one", "Shop");
    stores(&h, other, "hello");
    let (h, mut terminal) = attached_again(&h, gate()).await;
    let prompt = terminal.hears().await;
    let sender = json!({
        "handle": "s-one", "title": "Shop", "isSession": true, "approvalsOff": true,
    });
    assert_eq!(prompt["params"]["sender"], sender);
    drop(h);
}

#[tokio::test(start_paused = true)]
async fn the_first_start_gets_nothing_old() {
    let (h, mut terminal) = attached_as(gate(), |messenger| {
        let (owner, chat) = (messenger.owner_id(), messenger.conversation());
        let old = messenger.message(chat, owner, MessageKind::Text, "old");
        messenger.keep_in_history(old);
    })
    .await;
    terminal.hears_nothing().await;
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn too_many_are_cut_and_the_owner_reads_how_many() {
    let (h, _terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    settle().await;
    let owner = h.messenger.owner_id();
    for index in 0..25 {
        stores(&h, owner, &format!("mine {index}."));
    }
    for index in 0..22 {
        stores(&h, other, &format!("theirs {index}."));
    }
    let (h, mut terminal) = attached_again(&h, gate()).await;
    let mut texts = Vec::new();
    for _ in 0..40 {
        texts.push(heard(&mut terminal).await);
    }
    terminal.hears_nothing().await;
    let has = |text: &str| texts.iter().any(|heard| heard.contains(text));
    assert!(!has("mine 4.") && has("mine 5.") && has("mine 24."));
    assert!(!has("theirs 1.") && has("theirs 2.") && has("theirs 21."));
    h.reply_containing("5 older texts from while this session was offline were left out.")
        .await;
    h.reply_containing(
        "2 older texts of @s-one from while this session was offline were left out.",
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let replies = h.replies();
    let is_about_time = |reply: &String| reply.contains("could not find out in time");
    assert!(!replies.iter().any(is_about_time), "{replies:?}");
}

/// It was for the session as it was then.
#[tokio::test(start_paused = true)]
async fn a_missed_command_is_not_run() {
    let (h, _terminal) = session().await;
    settle().await;
    let owner = h.messenger.owner_id();
    let stop = stores(&h, owner, "/stop");
    stores(&h, owner, "/review this");
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["/review this"]).await;
    h.reply_containing("/stop was not run: this session was offline.")
        .await;
    assert!(read_to(&h, stop.conversation_id) > stop.seq);
}

/// A lost sign-in gives the session a new device, which starts at that moment.
#[tokio::test(start_paused = true)]
async fn a_new_connection_gets_what_came_in_between_before_newer_ones() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    settle().await;
    let connection = |state| h.messenger.inject(Event::ConnectionStateChanged(state));
    connection(ConnectionState::Connected);
    connection(ConnectionState::Offline);
    settle().await;
    stores(&h, other, "one");
    h.messenger.fail_next("chats", SdkError::Offline);
    connection(ConnectionState::Connected);
    settle().await;
    h.messenger.says_stated(other, "two", true);
    hears_all(&mut terminal, &["one", "two"]).await;
}

#[tokio::test(start_paused = true)]
async fn a_text_that_was_deleted_meanwhile_does_not_come() {
    let (h, _terminal) = session().await;
    settle().await;
    let owner = h.messenger.owner_id();
    let gone = stores(&h, owner, "one");
    h.messenger.change_in_history(Message {
        body: None,
        deleted: true,
        ..gone
    });
    stores(&h, owner, "two");
    let prepare = |messenger: &crate::messenger::TestMessenger| {
        messenger.fail_next("chats", SdkError::Timeout);
    };
    let (_h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
    hears_all(&mut terminal, &["two"]).await;
}

/// A session may write 150 in 5 minutes, so a short break must not cost the most of them.
#[tokio::test(start_paused = true)]
async fn a_chat_of_an_own_session_brings_more() {
    let (h, _terminal) = session().await;
    settle().await;
    let others = ["s-one", "s-two"].map(|handle| h.messenger.add_session(handle, "Shop"));
    for (index, other) in others.iter().enumerate() {
        for number in 0..160 {
            stores(&h, *other, &format!("{index}:{number}."));
        }
    }
    let owner = h.messenger.owner_id();
    for number in 0..25 {
        stores(&h, owner, &format!("mine:{number}."));
    }
    let listed = others.map(|user_id| push_sdk::OtherSession {
        user_id,
        handle: None,
        display_name: "Shop".into(),
        computer_id: uuid::Uuid::nil(),
        computer_name: "Desk".into(),
        online: Some(true),
    });
    let prepare = |messenger: &crate::messenger::TestMessenger| {
        messenger.set_sessions(listed.to_vec());
        messenger.fail_next("other_sessions", SdkError::Timeout);
    };
    let (h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
    let mut texts = Vec::new();
    for _ in 0..220 {
        texts.push(heard(&mut terminal).await);
    }
    terminal.hears_nothing().await;
    let count = |words: &str| texts.iter().filter(|text| text.contains(words)).count();
    // 200 of all own sessions together, and the owner's 20 beside them.
    let mut counts = [count("0:"), count("1:")];
    counts.sort_unstable();
    assert_eq!((counts, count("mine:")), ([50, 150], 20));
    assert!(count(":159.") == 2 && count("mine:24.") == 1, "the newest");
    h.reply_containing("10 older texts of @s-").await;
    h.reply_containing("110 older texts of @s-").await;
}
