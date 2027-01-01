//! What happens to each text of an attached session when the bridge, the program or the connection
//! ends at a bad moment.

use std::time::Duration;

use push_sdk::{ConnectionState, ConversationId, Event, Message, SdkError, UserId};
use serde_json::{Value, json};

use super::missed_tests::{gate, heard, hears_all, read_to, session, stores};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::{attached_again, attached_again_as, attached_as};
use crate::core::tests::{Harness, settle};
use crate::messenger::TestMessenger;

/// The owner writes `text`, and the server keeps it.
pub(super) fn says(h: &Harness, sender: UserId, text: &str) -> Message {
    let said = h.messenger.says_stated(sender, text, true);
    h.messenger.keep_in_history(said.clone());
    said
}

pub(super) async fn prompt(terminal: &mut Terminal, text: &str) -> Value {
    let prompt = terminal.hears().await;
    assert_eq!(prompt["method"], "session/prompt", "{prompt}");
    let heard = prompt["params"]["text"].as_str().unwrap();
    assert!(heard.contains(text), "{heard} instead of {text}");
    prompt
}

/// The program says that the turn of the chat's `text` began.
pub(super) async fn begins(terminal: &mut Terminal, text: &str) {
    let began = json!({ "origin": "remote", "text": text });
    terminal.tells("attach/prompt", began).await;
    turn_runs(terminal).await;
}

pub(super) async fn turn_runs(terminal: &mut Terminal) {
    let turn = json!({ "turnId": "t1", "phase": "thinking" });
    terminal.tells("event/activity", turn).await;
    settle().await;
}

/// The program closes the pipes, and the bridge ends as it should.
pub(super) async fn closes(mut h: Harness, terminal: Terminal) -> Harness {
    drop(terminal);
    tokio::time::sleep(Duration::from_secs(1)).await;
    h.stop().await.unwrap();
    h
}

pub(super) fn has_said(h: &Harness, words: &[&str]) -> bool {
    let replies = h.replies();
    let has_all = |reply: &String| words.iter().all(|word| reply.contains(word));
    replies.iter().any(has_all)
}

fn connection(h: &Harness, state: ConnectionState) {
    h.messenger.inject(Event::ConnectionStateChanged(state));
}

/// A short time without the server, in which `meanwhile` happens there.
async fn drop_of_the_connection(h: &Harness, meanwhile: impl FnOnce()) {
    connection(h, ConnectionState::Connected);
    connection(h, ConnectionState::Offline);
    settle().await;
    meanwhile();
    connection(h, ConnectionState::Connected);
    settle().await;
}

// 1. A text whose turn began does not run again.

#[tokio::test(start_paused = true)]
async fn a_text_whose_turn_began_never_runs_again_by_itself() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    let owner = h.messenger.owner_id();
    // The program has the text of another session and says nothing about it yet.
    says(&h, other, "which version?");
    prompt(&mut terminal, "which version?").await;
    says(&h, owner, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    begins(&mut terminal, "deploy it").await;
    tokio::time::sleep(Duration::from_secs(20 * 60)).await;

    let (h, mut terminal) = attached_again(&h, gate()).await;
    // Nobody saw the other one.
    hears_all(&mut terminal, &["which version?"]).await;
    assert!(
        has_said(&h, &["\"deploy it\"", "may still go on"]),
        "{:?}",
        h.replies()
    );
    // That is said once.
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    assert!(!has_said(&h, &["deploy it"]), "{:?}", h.replies());
}

/// The begin is written down at once, and not with the next look at the clock.
#[tokio::test(start_paused = true)]
async fn the_begin_of_a_turn_is_noted_at_once() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    let began = json!({ "origin": "remote", "text": "deploy it" });
    terminal.tells("attach/prompt", began).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    assert!(
        has_said(&h, &["\"deploy it\"", "may still go on"]),
        "{:?}",
        h.replies()
    );
}

/// The bridge was killed after it gave the text, and before it heard of a turn.
#[tokio::test(start_paused = true)]
async fn when_it_is_unclear_the_owner_hears_it_and_nothing_runs() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    let helper = crate::core::own_agents::tests::add_own_agent(&h.messenger, "helper");
    says(&h, owner, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    says(&h, helper, "a private plan");
    prompt(&mut terminal, "a private plan").await;
    let waits = says(&h, helper, "three");
    settle().await;

    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["three"]).await;
    assert!(
        has_said(&h, &["not clear", "\"deploy it\""]),
        "{:?}",
        h.replies()
    );
    assert!(
        has_said(&h, &["not clear", "a text of @helper"]),
        "{:?}",
        h.replies()
    );
    assert!(!has_said(&h, &["a private plan"]));
    assert_eq!(read_to(&h, waits.conversation_id), waits.seq);
}

// 2. The program closes before the turn begins.

#[tokio::test(start_paused = true)]
async fn a_prompt_that_the_closing_program_did_not_begin_comes_again() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "one");
    prompt(&mut terminal, "one").await;
    let h = closes(h, terminal).await;
    assert!(!has_said(&h, &["session/prompt"]), "{:?}", h.replies());
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["one"]).await;
    assert!(!has_said(&h, &["one"]), "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_the_closing_program_did_not_take_comes_again() {
    let (h, mut terminal) = session().await;
    turn_runs(&mut terminal).await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "one");
    assert_eq!(terminal.hears().await["method"], "session/steer");
    let h = closes(h, terminal).await;
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["one"]).await;
}

/// Neither when it closes in the middle of the turn, nor for a text that went into a running one.
#[tokio::test(start_paused = true)]
async fn what_the_closing_program_had_begun_is_only_said() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    begins(&mut terminal, "deploy it").await;
    says(&h, owner, "and the docs");
    let steer = terminal.hears().await;
    assert_eq!(steer["method"], "session/steer");
    terminal
        .says(json!({ "id": steer["id"], "result": { "ok": true } }))
        .await;
    settle().await;
    let h = closes(h, terminal).await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    for text in ["\"deploy it\"", "\"and the docs\""] {
        assert!(
            has_said(&h, &[text, "may still go on"]),
            "{:?}",
            h.replies()
        );
    }
}

/// A turn that ended is over, whatever comes then.
#[tokio::test(start_paused = true)]
async fn a_turn_that_ended_is_not_called_interrupted() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "deploy it");
    let asked = prompt(&mut terminal, "deploy it").await;
    begins(&mut terminal, "deploy it").await;
    says(&h, owner, "and the docs");
    let steer = terminal.hears().await;
    for id in [&steer["id"], &asked["id"]] {
        terminal
            .says(json!({ "id": id, "result": { "ok": true } }))
            .await;
        settle().await;
    }
    terminal
        .tells("event/turnEnded", json!({ "turnId": "t1" }))
        .await;
    settle().await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    assert_eq!(h.replies(), Vec::<String>::new());
}

// 4. The server does not give a chat.

#[tokio::test(start_paused = true)]
async fn a_chat_that_cannot_be_read_is_read_at_the_next_connection() {
    let (h, _terminal) = session().await;
    settle().await;
    let owner = h.messenger.owner_id();
    let missed = stores(&h, owner, "one");
    let other = h.messenger.add_session("s-one", "Shop");
    stores(&h, other, "two");
    let chat = missed.conversation_id;
    let prepare = |messenger: &TestMessenger| messenger.fail_history(chat, 1);
    let (h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
    // The other chat is fine, and the owner reads that something is missing.
    hears_all(&mut terminal, &["two"]).await;
    assert!(has_said(&h, &["cannot be read now"]), "{:?}", h.replies());
    // A live text comes, and the read position stays before the missing one.
    let live = says(&h, owner, "three");
    hears_all(&mut terminal, &["three"]).await;
    assert!(read_to(&h, chat).is_none_or(|seq| Some(seq) < missed.seq));

    drop_of_the_connection(&h, || ()).await;
    hears_all(&mut terminal, &["one"]).await;
    assert_eq!(read_to(&h, chat), live.seq);
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn without_the_list_of_chats_nothing_is_skipped() {
    let (h, _terminal) = session().await;
    settle().await;
    let owner = h.messenger.owner_id();
    stores(&h, owner, "one");
    let prepare = |messenger: &TestMessenger| {
        messenger.fail_next("chats", SdkError::Invalid("no".into()));
    };
    let (h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
    says(&h, owner, "two");
    hears_all(&mut terminal, &["two"]).await;
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["one"]).await;
}

// 5. The bridge is killed while it gives the texts on.

#[tokio::test(start_paused = true)]
async fn all_texts_are_recorded_before_the_first_one_is_given() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    turn_runs(&mut terminal).await;
    drop_of_the_connection(&h, || {
        for text in ["one", "two", "three"] {
            stores(&h, owner, text);
        }
    })
    .await;
    // The bridge waits for the answer to the first one.
    assert_eq!(terminal.hears().await["method"], "session/steer");
    let noted = serde_json::to_value(h.state.get().unhandled.seen).unwrap();
    let chat = h.messenger.conversation().to_string();
    let texts = noted[&chat]["texts"].as_object().expect("a record of each");
    let stages: Vec<&str> = texts.values().filter_map(Value::as_str).collect();
    assert_eq!(stages, ["handed", "known", "known"]);
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["two", "three"]).await;
    assert!(has_said(&h, &["not clear", "\"one\""]), "{:?}", h.replies());
}

// 6. Old commands.

async fn stop_while_away(h: &Harness) {
    let owner = h.messenger.owner_id();
    connection(h, ConnectionState::Connected);
    connection(h, ConnectionState::Offline);
    settle().await;
    let stop = stores(h, owner, "/stop");
    connection(h, ConnectionState::Connected);
    // The server gives it in the history, and to the device too.
    h.messenger.inject(Event::MessageAdded(stop));
    tokio::time::sleep(Duration::from_secs(2)).await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_from_a_short_drop_stops_the_turn_that_it_meant_once() {
    let (h, mut terminal) = session().await;
    turn_runs(&mut terminal).await;
    stop_while_away(&h).await;
    let asked = terminal.hears().await;
    assert_eq!(asked["method"], "session/interrupt");
    terminal
        .says(json!({ "id": asked["id"], "result": {} }))
        .await;
    terminal.hears_nothing().await;
    assert!(!has_said(&h, &["was not run"]), "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn a_stop_without_its_turn_is_not_run() {
    let (h, mut terminal) = session().await;
    turn_runs(&mut terminal).await;
    terminal
        .tells("event/turnEnded", json!({ "turnId": "t1" }))
        .await;
    settle().await;
    stop_while_away(&h).await;
    terminal.hears_nothing().await;
    let not_run = |reply: &&String| reply.contains("/stop was not run");
    assert_eq!(h.replies().iter().filter(not_run).count(), 1);
}

async fn told(terminal: &mut Terminal, method: &str, params: Value) {
    terminal.tells(method, params).await;
    settle().await;
}

fn began(text: &str) -> Value {
    json!({ "origin": "remote", "text": text })
}

/// The turn is not seen yet: nothing came of it.
#[tokio::test(start_paused = true)]
async fn a_stop_from_a_short_drop_stops_a_silent_turn() {
    let (h, mut terminal) = session().await;
    h.messenger.owner_says("go on");
    terminal.hears().await;
    told(&mut terminal, "attach/prompt", began("go on")).await;
    stop_while_away(&h).await;

    assert_eq!(terminal.hears().await["method"], "session/interrupt");
}

/// The work that it meant ended in the break, with a turn or without one.
#[tokio::test(start_paused = true)]
async fn a_late_stop_does_not_hit_the_next_work() {
    for has_turn in [true, false] {
        let (h, mut terminal) = session().await;
        h.messenger.owner_says("go on");
        let prompt = terminal.hears().await;
        told(&mut terminal, "attach/prompt", began("go on")).await;
        connection(&h, ConnectionState::Connected);
        connection(&h, ConnectionState::Offline);
        settle().await;
        let stop = stores(&h, h.messenger.owner_id(), "/stop");
        if has_turn {
            let complete = json!({ "interrupted": false });
            told(&mut terminal, "event/turnComplete", complete).await;
        }
        let failed = json!({ "ok": false, "error": "no provider" });
        terminal
            .says(json!({ "id": prompt["id"], "result": failed }))
            .await;
        settle().await;
        let next = json!({ "origin": "terminal", "text": "the next work" });
        told(&mut terminal, "attach/prompt", next).await;
        connection(&h, ConnectionState::Connected);
        h.messenger.inject(Event::MessageAdded(stop));

        terminal.hears_nothing().await;
        assert!(has_said(&h, &["/stop was not run"]), "{has_turn}");
    }
}

/// The work began after the first break, and the second one comes while the `/stop` is unread.
#[tokio::test(start_paused = true)]
async fn a_second_drop_does_not_make_an_old_stop_hit_newer_work() {
    for is_refused in [true, false] {
        let (h, mut terminal) = session().await;
        connection(&h, ConnectionState::Connected);
        connection(&h, ConnectionState::Offline);
        settle().await;
        let stop = stores(&h, h.messenger.owner_id(), "/stop");
        let release = if is_refused {
            h.messenger.fail_history(stop.conversation_id, 1);
            None
        } else {
            Some(h.messenger.hold_next("history"))
        };
        connection(&h, ConnectionState::Connected);
        settle().await;
        assert_eq!(has_said(&h, &["cannot be read now"]), is_refused);

        let next = json!({ "origin": "terminal", "text": "the next work" });
        told(&mut terminal, "attach/prompt", next).await;
        connection(&h, ConnectionState::Offline);
        settle().await;
        drop(release);
        connection(&h, ConnectionState::Connected);

        terminal.hears_nothing().await;
        assert!(has_said(&h, &["/stop was not run"]), "{is_refused}");
    }
}

// 7. The room.

#[tokio::test(start_paused = true)]
async fn missed_texts_take_no_room_from_live_ones() {
    let (h, _terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    settle().await;
    for index in 0..20 {
        stores(&h, other, &format!("old {index}."));
    }
    let (h, mut terminal) = attached_again(&h, gate()).await;
    // The program has the first, and the others wait behind it.
    let first = prompt(&mut terminal, "old 0.").await;
    for text in ["live 1", "live 2", "live 3"] {
        says(&h, other, text);
    }
    settle().await;
    terminal
        .says(json!({ "id": first["id"], "result": { "ok": true } }))
        .await;
    for index in 1..20 {
        assert!(
            heard(&mut terminal)
                .await
                .contains(&format!("old {index}."))
        );
    }
    hears_all(&mut terminal, &["live 1", "live 2", "live 3"]).await;
    assert!(!has_said(&h, &["did not reach"]), "{:?}", h.replies());
}

/// A session may write as much in one turn as the server lets through, and this one may be busy.
#[tokio::test(start_paused = true)]
async fn a_busy_session_gets_all_that_another_one_writes() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    says(&h, other, "text 0.");
    let first = prompt(&mut terminal, "text 0.").await;
    for index in 1..150 {
        says(&h, other, &format!("text {index}."));
    }
    settle().await;
    terminal
        .says(json!({ "id": first["id"], "result": { "ok": true } }))
        .await;
    for index in 1..150 {
        let text = heard(&mut terminal).await;
        assert!(text.contains(&format!("text {index}.")), "{text}");
    }
    assert!(!has_said(&h, &["did not reach"]), "{:?}", h.replies());
}

/// Two others that write a lot leave some room for the rest.
#[tokio::test(start_paused = true)]
async fn busy_sessions_leave_room_for_another_one() {
    let (h, mut terminal) = session().await;
    let loud = ["s-one", "s-two"].map(|handle| h.messenger.add_session(handle, "Shop"));
    for sender in loud {
        says(&h, sender, "first");
        prompt(&mut terminal, "first").await;
        for index in 0..150 {
            says(&h, sender, &format!("loud {index}."));
        }
    }
    let quiet = h.messenger.add_session("s-three", "Cart");
    for index in 0..10 {
        says(&h, quiet, &format!("quiet {index}."));
    }
    for index in 0..10 {
        let text = heard(&mut terminal).await;
        assert!(text.contains(&format!("quiet {index}.")), "{text}");
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!has_said(&h, &["@s-three"]), "{:?}", h.replies());
}

/// What an earlier run left and what is new have one limit, and the newest stay.
#[tokio::test(start_paused = true)]
async fn open_and_new_texts_have_one_limit_together() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    says(&h, other, "given");
    let given = prompt(&mut terminal, "given").await;
    for index in 0..10 {
        says(&h, other, &format!("open {index}."));
    }
    settle().await;
    for index in 0..15 {
        stores(&h, other, &format!("new {index}."));
    }
    let report = json!({ "promptId": given["params"]["promptId"], "state": "refused" });
    terminal.tells("attach/promptState", report).await;
    // The next one waits for its state too, so nine are open and one is with the program.
    prompt(&mut terminal, "open 0.").await;
    settle().await;

    let (h, mut terminal) = attached_again(&h, gate()).await;
    let mut texts = Vec::new();
    for _ in 0..21 {
        texts.push(heard(&mut terminal).await);
    }
    terminal.hears_nothing().await;
    let has = |text: &str| texts.iter().any(|heard| heard.contains(text));
    assert!(
        has("open 0."),
        "the program had it, so it has its own place"
    );
    assert!(
        !has("open 4.") && has("open 5.") && has("new 14."),
        "{texts:?}"
    );
    h.reply_containing("4 older texts of @s-one from while this session was offline")
        .await;
}

// 8. A text answers only a card that its writer can have seen.

/// What is open in the terminal, and the old words that would answer it.
fn requests() -> [(&'static str, Value, &'static str); 2] {
    let tool = json!({ "toolName": "Bash", "inputPreview": "rm -r build" });
    let question = json!({
        "question": "Session \"Shop\" asks: run it?", "options": ["Allow once", "Refuse"],
    });
    [
        ("request/permission", tool, "yes"),
        ("request/question", question, "1"),
    ]
}

/// The program hears `text` as a text, and no answer to `r-1`.
async fn is_no_answer(terminal: &mut Terminal, text: &str) {
    let heard = terminal.hears().await;
    assert_eq!(heard["method"], "session/prompt", "{heard}");
    assert_eq!(heard["params"]["text"], text);
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn a_missed_text_answers_no_card_at_the_start() {
    for (method, params, text) in requests() {
        let (h, _terminal) = session().await;
        settle().await;
        let owner = h.messenger.owner_id();
        stores(&h, owner, text);
        // The history takes a moment, and the request comes before it.
        let prepare = |messenger: &TestMessenger| messenger.delay_answers(Duration::from_secs(3));
        let (h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
        terminal
            .says(json!({ "id": "r-1", "method": method, "params": params }))
            .await;
        h.card(1).await;
        is_no_answer(&mut terminal, text).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_missed_text_answers_no_card_after_a_reconnect() {
    for (method, params, text) in requests() {
        let (h, mut terminal) = session().await;
        settle().await;
        let owner = h.messenger.owner_id();
        connection(&h, ConnectionState::Connected);
        connection(&h, ConnectionState::Offline);
        settle().await;
        stores(&h, owner, text);
        terminal
            .says(json!({ "id": "r-1", "method": method, "params": params }))
            .await;
        h.card(1).await;
        connection(&h, ConnectionState::Connected);
        is_no_answer(&mut terminal, text).await;
        // One that was written after the card was there is an answer.
        h.messenger.owner_says(text);
        assert_eq!(terminal.hears().await["id"], "r-1");
    }
}

/// The card is on its way, so nobody has seen it.
#[tokio::test(start_paused = true)]
async fn a_text_from_before_the_card_is_no_answer() {
    for (method, params, text) in requests() {
        let (h, mut terminal) = attached_as(gate(), |_| {}).await;
        let chat: ConversationId = h.messenger.conversation();
        let owner = h.messenger.owner_id();
        let kind = push_sdk::MessageKind::Text;
        // The server has both before the card. One comes before the card is there, one after.
        let [first, second] = [(), ()].map(|()| h.messenger.message(chat, owner, kind, text));
        h.messenger.hold_outcomes();
        let request = json!({ "id": "r-1", "method": method, "params": params });
        terminal.says(request).await;
        h.card(1).await;
        h.messenger.inject(Event::MessageAdded(first));
        is_no_answer(&mut terminal, text).await;
        h.messenger.release_outcomes();
        settle().await;
        h.messenger.inject(Event::MessageAdded(second));
        is_no_answer(&mut terminal, text).await;
        h.messenger.owner_says(text);
        assert_eq!(terminal.hears().await["id"], "r-1");
    }
}
