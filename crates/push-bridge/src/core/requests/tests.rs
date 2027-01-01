//! Typed texts while a card is open, and cards that close on the server too.

use std::time::Duration;

use push_sdk::{ClientMsgId, ConnectionState, Event};
use serde_json::{Value, json};

use crate::backend::{Answer, RequestKind};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::{attached_again_as, attached_as};
use crate::core::tests::{Harness, settle};
use crate::messenger::{TestMessenger, param, template};

fn colours() -> RequestKind {
    RequestKind::Question {
        question: "Which?".into(),
        options: vec!["Red".into(), "Blue".into()],
        multi_select: false,
        allow_free_text: false,
    }
}

/// What the card `id` says now, if it was closed on the server: it is no card then.
fn closed(h: &Harness, id: ClientMsgId) -> Option<String> {
    let edits = h.messenger.edits();
    let (_, body) = edits.iter().rev().find(|(edited, _)| *edited == id)?;
    assert_eq!(template(body), "agent.reply@1", "nobody can answer it");
    param(body, "text")
}

async fn session() -> (Harness, Terminal) {
    attached_as(json!({}), |_| {}).await
}

async fn asks(terminal: &mut Terminal, id: &str, method: &str, params: Value) {
    terminal
        .says(json!({ "id": id, "method": method, "params": params }))
        .await;
}

fn question() -> Value {
    json!({ "question": "Session \"Shop\" asks: run it?", "options": ["Allow once", "Refuse"] })
}

/// The question of another session blocks nothing in the program, and the terminal still asks.
#[tokio::test(start_paused = true)]
async fn what_is_no_answer_goes_to_the_program_and_the_card_stays() {
    let (h, mut terminal) = session().await;
    let plan = json!({ "plan": "1. edit" });
    for (method, params, answer, expected) in [
        (
            "request/question",
            question(),
            "2",
            json!({ "answer": "Refuse" }),
        ),
        (
            "request/planApproval",
            plan,
            "no",
            json!({ "approve": false }),
        ),
    ] {
        asks(&mut terminal, "r-1", method, params).await;
        settle().await;
        for text in ["go on with the cart", "and the shop"] {
            h.messenger.owner_says(text);
            let prompt = terminal.hears().await;
            assert_eq!(prompt["method"], "session/prompt");
            assert_eq!(prompt["params"]["text"], text);
            terminal
                .says(json!({ "id": prompt["id"], "result": { "ok": true } }))
                .await;
        }
        assert!(!h.replies().iter().any(|reply| reply.contains("Pick one")));
        h.messenger.owner_says(answer);
        let answered = terminal.hears().await;
        assert_eq!(answered["id"], "r-1");
        assert_eq!(answered["result"], expected);
    }
}

/// Here the turn waits for the answer, so the text waits too.
#[tokio::test(start_paused = true)]
async fn what_is_no_answer_waits_until_the_question_is_answered() {
    let h = Harness::started().await;
    let answer = h.backend.request(colours());
    h.card(1).await;
    h.messenger.owner_says("green");
    h.messenger.owner_says("and tell me why");
    h.reply_containing("Pick one of the options").await;
    settle().await;
    assert_eq!(h.count("prompt"), 0);
    h.messenger.owner_says("2");
    assert_eq!(answer.await, Ok(Answer::Question("Blue".into())));
    settle().await;
    let calls = h.backend.calls();
    let prompts: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("prompt"))
        .collect();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("green") && prompts[0].contains("and tell me why"));
}

/// Another text still rejects, and the agent reads it.
#[tokio::test(start_paused = true)]
async fn a_text_that_rejects_a_request_reaches_the_agent() {
    let plan = || RequestKind::Plan {
        plan: "1. edit".into(),
    };
    let permission = || RequestKind::Permission {
        tool: "Bash".into(),
        preview: "ls".into(),
    };
    for (request, text, answer, is_passed_on) in [
        (permission(), "use npm", Answer::Permission(false), true),
        (permission(), "no", Answer::Permission(false), false),
        (plan(), "change step 1", Answer::Plan(false), true),
        (plan(), "no", Answer::Plan(false), false),
    ] {
        let h = Harness::started().await;
        let answered = h.backend.request(request);
        h.card(1).await;
        h.messenger.owner_says(text);
        assert_eq!(answered.await, Ok(answer));
        settle().await;
        let prompted = usize::from(is_passed_on);
        assert_eq!(h.count(&format!("prompt {text}")), prompted, "{text}");
    }
    // Approvals stay on, and the text is not lost.
    let h = Harness::started().await;
    h.messenger.owner_says("/mode bypass");
    h.card(1).await;
    h.messenger.owner_says("fix the cart");
    h.reply_containing("Approvals stay on.").await;
    settle().await;
    assert_eq!(h.count("prompt fix the cart"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_was_settled_elsewhere_closes_on_the_server() {
    let (h, mut terminal) = session().await;
    terminal.asks(json!("r-1")).await;
    let card = h.card(1).await;
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        closed(&h, card).as_deref(),
        Some("Answered in the terminal.")
    );

    terminal.asks(json!("r-2")).await;
    let card = h.card(2).await;
    h.messenger.owner_says("yes");
    assert_eq!(terminal.hears().await["id"], "r-2");
    settle().await;
    assert_eq!(closed(&h, card).as_deref(), Some("Answered in the chat."));

    // The server closes a card that is answered by itself.
    terminal.asks(json!("r-3")).await;
    let card = h.card(3).await;
    h.messenger.answer(card, &["approve"]);
    assert_eq!(terminal.hears().await["id"], "r-3");
    settle().await;
    assert_eq!(closed(&h, card), None);
}

#[tokio::test(start_paused = true)]
async fn a_card_closes_when_its_time_or_its_bridge_ends() {
    let h = Harness::started().await;
    let answered = h.backend.request(colours());
    let card = h.card(1).await;
    assert_eq!(answered.await, Ok(Answer::Decline));
    settle().await;
    assert_eq!(closed(&h, card).as_deref(), Some("No answer; skipped"));

    let (mut h, mut terminal) = session().await;
    terminal.asks(json!("r-1")).await;
    let card = h.card(1).await;
    h.stop().await.unwrap();
    assert_eq!(
        closed(&h, card).as_deref(),
        Some("Still open in the terminal.")
    );
}

/// A session with an open card that the server has. `finish` ends the run.
async fn with_a_card() -> (Harness, Terminal, ClientMsgId) {
    let (h, mut terminal) = session().await;
    terminal.asks(json!("r-1")).await;
    let card = h.card(1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sent = h.messenger.sent_rich();
    let body = &sent.iter().find(|(id, _)| *id == card).unwrap().1;
    h.messenger.keep_own_in_history(card, body);
    (h, terminal, card)
}

async fn next_run(h: &Harness, prepare: impl FnOnce(&TestMessenger)) -> Harness {
    let (h, _terminal) = attached_again_as(h, json!({}), prepare).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    h
}

const OLD: &str = "Not answered here: the connection to the session ended.";

/// The bridge was killed, so the next run closes the card that nobody listens to any more.
#[tokio::test(start_paused = true)]
async fn an_old_card_closes_after_a_restart() {
    let (h, _terminal, card) = with_a_card().await;
    let h = next_run(&h, |_| {}).await;
    assert_eq!(closed(&h, card).as_deref(), Some(OLD));
    let h = next_run(&h, |_| {}).await;
    assert_eq!(h.messenger.edits(), [], "once");
}

/// What was said on the card waits in memory for the server. So it is said again.
#[tokio::test(start_paused = true)]
async fn a_card_is_open_until_the_server_has_its_end() {
    let (h, mut terminal, card) = with_a_card().await;
    h.messenger.hold_outcomes();
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let h = next_run(&h, |_| {}).await;
    let said = closed(&h, card);
    assert_eq!(said.as_deref(), Some("Answered in the terminal."));
    let h = next_run(&h, |_| {}).await;
    assert_eq!(h.messenger.edits(), []);
}

/// The same when the program closed while the server was away.
#[tokio::test(start_paused = true)]
async fn a_card_of_an_end_without_the_server_closes_later() {
    let (mut h, _terminal, card) = with_a_card().await;
    h.messenger.hold_outcomes();
    h.stop().await.unwrap();
    let h = next_run(&h, |_| {}).await;
    let said = closed(&h, card);
    assert_eq!(said.as_deref(), Some("Still open in the terminal."));
}

#[tokio::test(start_paused = true)]
async fn a_card_that_cannot_be_read_now_closes_at_a_later_start() {
    let (h, _terminal, card) = with_a_card().await;
    let chat = h.messenger.conversation();
    let h = next_run(&h, |messenger| messenger.fail_history(chat, 10)).await;
    assert_eq!(closed(&h, card), None);
    let h = next_run(&h, |_| {}).await;
    assert_eq!(closed(&h, card).as_deref(), Some(OLD));
}

/// Such as one that is too old to be changed.
#[tokio::test(start_paused = true)]
async fn a_card_that_the_server_refuses_to_change_is_given_up() {
    let (h, _terminal, card) = with_a_card().await;
    let h = next_run(&h, TestMessenger::refuse_next_edit).await;
    assert!(closed(&h, card).is_some(), "it was tried");
    let h = next_run(&h, |_| {}).await;
    assert_eq!(h.messenger.edits(), []);
}

/// A lost sign-in: the new device has nothing of what the old one wanted to send.
#[tokio::test(start_paused = true)]
async fn a_card_closes_after_a_new_sign_in_when_its_end_was_lost() {
    let (h, mut terminal, card) = with_a_card().await;
    let connection = |state| h.messenger.inject(Event::ConnectionStateChanged(state));
    connection(ConnectionState::Connected);
    settle().await;
    h.messenger.hold_outcomes();
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    // The same device still has it in its outbox.
    for (is_new, edits) in [(false, 1), (true, 2)] {
        connection(ConnectionState::Connecting);
        settle().await;
        if is_new {
            h.messenger.change_device();
        }
        connection(ConnectionState::Connected);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(h.messenger.edits().len(), edits);
    }
    let said = closed(&h, card);
    assert_eq!(said.as_deref(), Some("Answered in the terminal."));
    // Now the server has it.
    let h = next_run(&h, |_| {}).await;
    assert_eq!(h.messenger.edits(), []);
}

/// Nobody answered: the pipe ended while the request was open.
#[tokio::test(start_paused = true)]
async fn a_card_of_a_session_that_closed_does_not_say_that_it_was_answered() {
    let words = "Not answered here: the session was closed or disconnected.";
    for has_time in [true, false] {
        let (mut h, terminal, card) = with_a_card().await;
        drop(terminal);
        if has_time {
            tokio::time::sleep(Duration::from_secs(1)).await;
        } else {
            settle().await;
        }
        h.stop().await.unwrap();
        assert_eq!(closed(&h, card).as_deref(), Some(words));
        let replies = h.replies();
        let is_wrong = |reply: &String| reply.contains("in the terminal");
        assert!(!replies.iter().any(is_wrong), "{replies:?}");
    }
}
