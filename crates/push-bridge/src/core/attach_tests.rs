//! An attached session ([`crate::coda::backend::attach`]) against the core: the owner's chat
//! and the terminal show the same session.

use std::sync::Arc;

use serde_json::json;

use super::tests::{Harness, settle};
use crate::coda::backend::attach::AttachBackend;
use crate::coda::backend::attach::tests::{Terminal, greeted, no_progress};

async fn attached() -> (Harness, Terminal) {
    let (mut terminal, attachment) = greeted().await;
    let mut h =
        Harness::custom(|events| Arc::new(AttachBackend::new(&attachment, no_progress(), events)));
    h.start();
    let asked = terminal.hears().await;
    assert_eq!(asked["method"], "session/getHistory");
    terminal
        .says(json!({ "id": asked["id"], "result": { "entries": [] } }))
        .await;
    settle().await;
    (h, terminal)
}

#[tokio::test(start_paused = true)]
async fn a_card_closes_and_says_so_when_the_terminal_answered_first() {
    let (h, mut terminal) = attached().await;
    terminal.asks(json!("r-1")).await;
    h.card(1).await;
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    h.reply_containing("Answered in the terminal.").await;
    // No card is open any more: the yes is a prompt.
    h.messenger.owner_says("yes");
    let prompt = terminal.hears().await;
    assert_eq!(prompt["method"], "session/prompt");
    assert_eq!(prompt["params"]["text"], "yes");
}

#[tokio::test(start_paused = true)]
async fn an_answer_on_the_card_reaches_the_terminal_once() {
    let (h, mut terminal) = attached().await;
    terminal.asks(json!("r-1")).await;
    h.card(1).await;
    h.messenger.owner_says("yes");
    let answer = terminal.hears().await;
    assert_eq!(answer["id"], "r-1");
    assert_eq!(answer["result"], json!({ "allow": true }));
    terminal.hears_nothing().await;
    assert!(
        !h.replies()
            .contains(&"Answered in the terminal.".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn the_owner_cannot_end_or_replace_the_session_from_the_chat() {
    let (h, mut terminal) = attached().await;
    let commands = [
        "/new",
        "/cd /other",
        "/resume abc",
        "/restart",
        "/clear",
        "/mode bypass",
        "/yolo",
        "/goal all of it",
    ];
    for command in commands {
        h.messenger.owner_says(command);
        settle().await;
    }
    terminal.hears_nothing().await;
    let told = |reply: &&String| *reply == "Do this in the terminal.";
    assert_eq!(h.replies().iter().filter(told).count(), commands.len());
    // A word of the agent's own still reaches it.
    h.messenger.owner_says("/review this");
    assert_eq!(terminal.hears().await["params"]["text"], "/review this");
}

#[tokio::test(start_paused = true)]
async fn a_prompt_from_the_terminal_and_its_answer_show_in_the_chat() {
    let (h, mut terminal) = attached().await;
    let prompt = json!({ "id": "p1", "origin": "terminal", "text": "fix the cart" });
    terminal.tells("attach/prompt", prompt).await;
    let turn = json!({ "turnId": "t1", "phase": "thinking" });
    terminal.tells("event/activity", turn).await;
    terminal
        .tells("event/assistantText", json!({ "delta": "Done: 2 files." }))
        .await;
    terminal
        .tells("event/turnEnded", json!({ "turnId": "t1" }))
        .await;
    h.reply_containing("From the terminal:\nfix the cart").await;
    settle().await;
    let (sent, edits) = (h.messenger.sent_rich(), h.messenger.edits());
    let mut bodies = sent.iter().chain(&edits);
    assert!(bodies.any(|(_, body)| body.contains("Done: 2 files.")));
}
