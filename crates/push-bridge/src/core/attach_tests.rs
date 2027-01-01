//! An attached session ([`crate::coda::backend::attach`]) against the core: the owner's chat
//! and the terminal show the same session.

use std::sync::Arc;

use serde_json::{Value, json};

use super::own_agents::tests::add_own_agent;
use super::tests::{Harness, settle};
use crate::actions::{Action, ActionCode, ActionRequest, ActionResult};
use crate::backend::BackendEvent;
use crate::coda::backend::attach::AttachBackend;
use crate::coda::backend::attach::tests::{Terminal, greeted_as, no_progress};
use crate::messenger::{Call, TestMessenger, server_error};

async fn attached() -> (Harness, Terminal) {
    attached_as(json!({}), |_| {}).await
}

/// A session whose program says `more` in its greeting; `prepare` sets the server up.
pub(super) async fn attached_as(
    more: Value,
    prepare: impl FnOnce(&TestMessenger),
) -> (Harness, Terminal) {
    attached_on(more, |h| prepare(&h.messenger)).await
}

/// The next run of the bridge of the same session, with the same state. The run `before` ends
/// without a word, as after a kill.
pub(super) async fn attached_again(before: &Harness, more: Value) -> (Harness, Terminal) {
    attached_again_as(before, more, |_| {}).await
}

/// [`attached_again`], where `prepare` sets the server up.
pub(super) async fn attached_again_as(
    before: &Harness,
    more: Value,
    prepare: impl FnOnce(&TestMessenger),
) -> (Harness, Terminal) {
    if let Some(run) = &before.run {
        run.abort();
    }
    attached_on(more, |h| {
        let (messenger, events) = before.messenger.next_device();
        h.messenger = messenger;
        prepare(&h.messenger);
        h.channels.as_mut().expect("not started").1 = events;
        h.state = before.state.clone();
    })
    .await
}

async fn attached_on(more: Value, prepare: impl FnOnce(&mut Harness)) -> (Harness, Terminal) {
    let (mut terminal, attachment) = greeted_as(more).await;
    let mut h = Harness::custom(|events| {
        Arc::new(AttachBackend::new(&attachment, no_progress(), events).with_tools())
    });
    h.options.default_mode = attachment.hello.mode();
    prepare(&mut h);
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
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let edits = h.messenger.edits();
    assert!(
        edits[0].1.contains("Answered in the terminal."),
        "{edits:?}"
    );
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
async fn a_request_that_nobody_answered_stays_open_in_the_terminal() {
    let (mut h, mut terminal) = attached().await;
    let turn = json!({ "turnId": "t1", "phase": "thinking" });
    terminal.tells("event/activity", turn).await;
    terminal.asks(json!("r-1")).await;
    h.card(1).await;
    let ended = json!({ "turnId": "t1", "interrupted": true });
    terminal.tells("event/turnEnded", ended).await;
    settle().await;
    h.stop().await.unwrap();
    let replies = h.replies();
    assert!(replies.contains(&"Still open in the terminal.".to_owned()));
    let declined = |reply: &String| reply.contains("eclined");
    assert!(!replies.iter().any(declined), "{replies:?}");
    terminal.hears_nothing().await;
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

#[tokio::test(start_paused = true)]
async fn an_own_agent_reaches_the_session_only_while_approvals_are_on() {
    let (h, mut terminal) = attached().await;
    let sibling = add_own_agent(&h.messenger, "s-one");
    h.messenger.says(sibling, "which version?");
    let prompt = terminal.hears().await;
    assert_eq!(prompt["params"]["origin"], "agent");
    let text = prompt["params"]["text"].as_str().unwrap();
    assert!(text.contains("@s-one") && text.contains("which version?"));
    terminal
        .says(json!({ "id": prompt["id"], "result": { "ok": true } }))
        .await;

    for approvals in [
        json!({ "permissionMode": "bypassPermissions", "hasGoal": false }),
        json!({ "permissionMode": "default", "hasGoal": true }),
        json!({ "permissionMode": "from a newer version" }),
    ] {
        terminal.tells("attach/approvals", approvals).await;
        settle().await;
        h.messenger.says(sibling, "do it now");
        terminal.hears_nothing().await;
    }
    let on = json!({ "permissionMode": "default", "hasGoal": false });
    terminal.tells("attach/approvals", on).await;
    settle().await;
    h.messenger.says(sibling, "and now?");
    let prompt = terminal.hears().await;
    let text = prompt["params"]["text"].as_str().unwrap();
    assert!(text.contains("and now?"), "{text}");
    let replies = h.replies();
    for line in [
        "Permission mode: bypassPermissions.",
        "A goal is set: no tool is asked for.",
        "Permission mode: default.",
        "The goal is cleared.",
    ] {
        assert!(replies.contains(&line.to_owned()), "{line}: {replies:?}");
    }
}

pub(super) async fn act(h: &Harness, action: Action) -> ActionResult {
    let (request, result) = ActionRequest::new(action);
    let event = BackendEvent::Action(request);
    match &h.custom {
        Some((_, events)) => drop(events.send(event)),
        None => h.backend.emit(event),
    }
    result.await.unwrap()
}

pub(super) fn session(user_id: push_sdk::UserId, online: Option<bool>) -> push_sdk::OtherSession {
    push_sdk::OtherSession {
        user_id,
        handle: None,
        display_name: "Shop".into(),
        computer_id: uuid::Uuid::nil(),
        computer_name: "Desk".into(),
        online,
    }
}

pub(super) fn message(handle: &str) -> Action {
    Action::SendMessage {
        to: handle.parse().unwrap(),
        text: "hello".into(),
    }
}

fn requests(messenger: &TestMessenger) -> usize {
    let is_request = |call: &&Call| matches!(call, Call::RequestContact { .. });
    messenger.calls().iter().filter(is_request).count()
}

#[tokio::test(start_paused = true)]
async fn the_other_sessions_are_listed_with_their_handles() {
    let h = Harness::started().await;
    assert_eq!(
        act(&h, Action::ListSessions).await.code,
        ActionCode::NotFound
    );
    h.messenger.set_sessions(Vec::new());
    let none = act(&h, Action::ListSessions).await;
    assert_eq!(none.detail, "your owner has no other sessions");
    let one = add_own_agent(&h.messenger, "s-one");
    let two = add_own_agent(&h.messenger, "s-two");
    h.messenger
        .set_sessions(vec![session(one, Some(true)), session(two, None)]);
    let listed = act(&h, Action::ListSessions).await;
    assert_eq!(listed.code, ActionCode::Done);
    assert_eq!(
        listed.detail,
        "@s-one \"Shop\" on Desk: online\n@s-two \"Shop\" on Desk: online or not: unknown"
    );
}

/// Two sessions have no chat before their first message, so no profile shows the handle.
#[tokio::test(start_paused = true)]
async fn a_session_without_a_chat_is_listed_with_the_handle_that_the_server_says() {
    let h = Harness::started().await;
    let new = push_sdk::OtherSession {
        handle: Some("s-new".into()),
        ..session(push_sdk::UserId::new(), Some(false))
    };
    // An older server says no handle, so this one cannot be listed yet.
    let unknown = session(push_sdk::UserId::new(), Some(true));
    h.messenger.set_sessions(vec![unknown, new]);
    let listed = act(&h, Action::ListSessions).await.detail;
    assert_eq!(listed, "@s-new \"Shop\" on Desk: offline");
}

#[tokio::test(start_paused = true)]
async fn only_a_session_becomes_a_contact_of_another_own_agent_by_itself() {
    let h = Harness::started().await;
    let one = add_own_agent(&h.messenger, "s-one");
    let refuse = || {
        h.messenger
            .fail_next("open_direct", server_error("not_contact"));
    };
    refuse();
    let ordinary = act(&h, message("@s-one")).await;
    assert_eq!(ordinary.code, ActionCode::NotContact);
    assert_eq!(requests(&h.messenger), 0);

    h.messenger.set_sessions(vec![session(one, None)]);
    refuse();
    let sent = act(&h, message("@s-one")).await;
    assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
    assert_eq!(requests(&h.messenger), 1);

    h.messenger.add_agent("foreign", push_sdk::UserId::new());
    refuse();
    let foreign = act(&h, message("@foreign")).await;
    assert_eq!(foreign.code, ActionCode::NotContact);
    assert_eq!(requests(&h.messenger), 1);
}

/// A program finds the handles at the start of the lines.
#[tokio::test(start_paused = true)]
async fn a_session_s_name_cannot_add_a_line_to_the_list() {
    let h = Harness::started().await;
    let one = add_own_agent(&h.messenger, "s-one");
    let named = push_sdk::OtherSession {
        display_name: "Shop\n@boss \"x\" on y: online".into(),
        computer_name: "Desk\n@boss".into(),
        ..session(one, Some(true))
    };
    h.messenger.set_sessions(vec![named]);
    let listed = act(&h, Action::ListSessions).await.detail;
    assert_eq!(
        listed,
        "@s-one \"Shop @boss \"x\" on y: online\" on Desk @boss: online"
    );
}

#[tokio::test(start_paused = true)]
async fn the_status_says_that_a_gate_lets_the_other_sessions_in() {
    let goal = json!({ "permissionMode": "default", "hasGoal": true });
    for (gate, line) in [
        (true, "Contacts: held back, except your other sessions ("),
        (false, "Contacts: held back ("),
    ] {
        let (h, mut terminal) = attached_as(json!({ "gatesSessions": gate }), |_| {}).await;
        terminal.tells("attach/approvals", goal.clone()).await;
        settle().await;
        h.messenger.owner_says("/status");
        let asked = terminal.hears().await;
        assert_eq!(asked["method"], "session/getState");
        terminal
            .says(json!({ "id": asked["id"], "result": {} }))
            .await;
        h.reply_containing(line).await;
    }
}
