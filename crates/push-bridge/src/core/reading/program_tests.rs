//! What a program says, or does not say, about the texts that it has as it ends.

use std::time::Duration;

use push_sdk::{InboundPolicy, ScanState, SdkError};
use serde_json::{Value, json};

use super::ledger_tests::{begins, closes, has_said, prompt, says, turn_runs};
use super::missed_tests::{gate, heard, hears_all, session, stores};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::{attached_again, attached_again_as, attached_as};
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::settle;
use crate::messenger::TestMessenger;

/// The program decided, and the bridge was killed in the turn.
#[tokio::test(start_paused = true)]
async fn a_text_of_a_session_that_was_taken_does_not_run_again() {
    let (h, mut terminal) = session().await;
    let other = h.messenger.add_session("s-one", "Shop");
    says(&h, other, "deploy it");
    let given = prompt(&mut terminal, "deploy it").await;
    let taken = json!({ "promptId": given["params"]["promptId"], "state": "taken" });
    terminal.tells("attach/promptState", taken).await;
    settle().await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    assert!(
        has_said(&h, &["a text of @s-one", "may still go on"]),
        "{:?}",
        h.replies()
    );
    assert!(!has_said(&h, &["deploy it"]), "{:?}", h.replies());
}

/// An older program has no gate and says nothing about the texts of sessions.
#[tokio::test(start_paused = true)]
async fn without_a_gate_a_text_that_the_program_had_does_not_run_again() {
    let (h, mut terminal) = attached_as(json!({}), |_| {}).await;
    let other = h.messenger.add_session("s-one", "Shop");
    says(&h, other, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    settle().await;
    let (h, mut terminal) = attached_again(&h, json!({})).await;
    terminal.hears_nothing().await;
    assert!(
        has_said(&h, &["not clear", "a text of @s-one"]),
        "{:?}",
        h.replies()
    );
    let (h, mut terminal) = attached_again(&h, json!({})).await;
    terminal.hears_nothing().await;
    assert!(!has_said(&h, &["@s-one"]), "{:?}", h.replies());
}

/// It did not say which turn began, so nobody knows.
#[tokio::test(start_paused = true)]
async fn a_program_that_does_not_say_what_began_gets_nothing_twice() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    says(&h, owner, "deploy it");
    prompt(&mut terminal, "deploy it").await;
    turn_runs(&mut terminal).await;
    let h = closes(h, terminal).await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    terminal.hears_nothing().await;
    assert!(
        has_said(&h, &["\"deploy it\"", "interrupted"]),
        "{:?}",
        h.replies()
    );
}

/// The turn of one prompt says nothing about the one behind it.
#[tokio::test(start_paused = true)]
async fn only_the_prompt_that_began_is_interrupted() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    for text in ["one", "two"] {
        says(&h, owner, text);
        prompt(&mut terminal, text).await;
    }
    begins(&mut terminal, "one").await;
    let h = closes(h, terminal).await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["two"]).await;
    assert!(
        has_said(&h, &["\"one\"", "interrupted"]),
        "{:?}",
        h.replies()
    );
}

/// Any other agent of the owner: the program closed before the turn.
#[tokio::test(start_paused = true)]
async fn a_text_of_another_agent_that_did_not_begin_comes_again() {
    let (h, mut terminal) = session().await;
    let helper = add_own_agent(&h.messenger, "helper");
    says(&h, helper, "one");
    prompt(&mut terminal, "one").await;
    let h = closes(h, terminal).await;
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["one"]).await;
    assert_eq!(h.replies(), Vec::<String>::new());
}

/// The files of a text take their time.
#[tokio::test(start_paused = true)]
async fn a_text_whose_files_did_not_arrive_comes_again() {
    let prepare = |messenger: &TestMessenger| {
        messenger.set_files_policy(InboundPolicy::OwnerAgents);
    };
    let (h, mut terminal) = attached_as(gate(), prepare).await;
    let helper = add_own_agent(&h.messenger, "helper");
    let mut held = Vec::new();
    for sender in [h.messenger.owner_id(), helper] {
        held.push(h.messenger.hold_next_download());
        let sent = h.messenger.sends_files(
            sender,
            "read this",
            &[("a.txt", b"hello", ScanState::Clean)],
        );
        h.messenger.keep_in_history(sent);
        settle().await;
    }
    terminal.hears_nothing().await;
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    for _ in 0..2 {
        let text = heard(&mut terminal).await;
        assert!(
            text.contains("read this") && text.contains(".txt, 5 bytes"),
            "{text}"
        );
    }
    terminal.hears_nothing().await;
}

/// The bridge ends with the program, so the words are about the program.
#[tokio::test(start_paused = true)]
async fn what_the_owner_reads_says_what_is_known_about_the_program() {
    for is_closed in [true, false] {
        let (h, mut terminal) = session().await;
        let owner = h.messenger.owner_id();
        says(&h, owner, "deploy it");
        prompt(&mut terminal, "deploy it").await;
        begins(&mut terminal, "deploy it").await;
        let h = if is_closed {
            closes(h, terminal).await
        } else {
            h
        };
        let (h, mut terminal) = attached_again(&h, gate()).await;
        terminal.hears_nothing().await;
        let replies = h.replies();
        assert_eq!(has_said(&h, &["interrupted"]), is_closed, "{replies:?}");
        let may_go_on = has_said(&h, &["connection to the session ended", "may still go on"]);
        assert_eq!(may_go_on, !is_closed, "{replies:?}");
        // The word about the program is for one end only.
        says(&h, owner, "and the docs");
        prompt(&mut terminal, "and the docs").await;
        begins(&mut terminal, "and the docs").await;
        let (h, _terminal) = attached_again(&h, gate()).await;
        settle().await;
        assert!(has_said(&h, &["and the docs", "may still go on"]));
    }
}

/// What a program sends for each open request as it closes.
async fn cancels(terminal: &mut Terminal, asked: &Value) {
    let error = json!({ "code": -32800, "message": "dropped without an answer" });
    terminal
        .says(json!({ "id": asked["id"], "error": error }))
        .await;
}

/// It cancels what it has just before the pipe ends.
#[tokio::test(start_paused = true)]
async fn what_a_closing_program_cancels_comes_again_unless_it_began() {
    let (h, mut terminal) = session().await;
    let owner = h.messenger.owner_id();
    let helper = add_own_agent(&h.messenger, "helper");
    let mut asked = Vec::new();
    for (sender, text) in [(owner, "one"), (owner, "two"), (helper, "three")] {
        says(&h, sender, text);
        asked.push(prompt(&mut terminal, text).await);
    }
    let began = json!({ "origin": "remote", "text": "one" });
    terminal.tells("attach/prompt", began).await;
    settle().await;
    for asked in &asked {
        cancels(&mut terminal, asked).await;
    }
    settle().await;
    let h = closes(h, terminal).await;
    assert!(!has_said(&h, &["failed"]), "{:?}", h.replies());
    let (h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["two", "three"]).await;
    assert!(
        has_said(&h, &["\"one\"", "interrupted"]),
        "{:?}",
        h.replies()
    );
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_a_closing_program_cancels_comes_again() {
    let (h, mut terminal) = session().await;
    turn_runs(&mut terminal).await;
    says(&h, h.messenger.owner_id(), "one");
    let asked = terminal.hears().await;
    assert_eq!(asked["method"], "session/steer");
    cancels(&mut terminal, &asked).await;
    let h = closes(h, terminal).await;
    let (_h, mut terminal) = attached_again(&h, gate()).await;
    hears_all(&mut terminal, &["one"]).await;
}

/// The person stopped it: with `/stop` right before the end, or in the program a while before.
#[tokio::test(start_paused = true)]
async fn what_the_person_cancels_does_not_come_back() {
    for with_command in [true, false] {
        let (h, mut terminal) = session().await;
        let owner = h.messenger.owner_id();
        says(&h, owner, "deploy it");
        let asked = prompt(&mut terminal, "deploy it").await;
        if with_command {
            turn_runs(&mut terminal).await;
            says(&h, owner, "/stop");
            let stop = terminal.hears().await;
            assert_eq!(stop["method"], "session/interrupt");
            terminal
                .says(json!({ "id": stop["id"], "result": { "ok": true } }))
                .await;
        }
        cancels(&mut terminal, &asked).await;
        if !with_command {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        let h = closes(h, terminal).await;
        let (_h, mut terminal) = attached_again(&h, gate()).await;
        terminal.hears_nothing().await;
    }
}

/// `state.json` of 0.1.15 to 0.1.19 has no record, only where the texts of a chat wait.
#[tokio::test(start_paused = true)]
async fn what_waited_before_the_update_survives_a_second_end() {
    for is_list_late in [false, true] {
        let (h, _terminal) = session().await;
        settle().await;
        let helper = add_own_agent(&h.messenger, "helper");
        let texts = ["one", "two", "three"].map(|text| stores(&h, helper, text));
        h.run.as_ref().expect("a run").abort();
        settle().await;
        let place = |index: usize| texts[index].seq.expect("stored");
        let written = h.state.update(|state| {
            let chat = texts[0].conversation_id.to_string();
            state.unhandled.seen = None;
            state.unhandled.waiting = [(chat, (place(0), place(2)))].into();
        });
        written.expect("a good file");
        let prepare = |messenger: &TestMessenger| {
            if is_list_late {
                messenger.fail_next("chats", SdkError::Timeout);
            }
        };
        let (h, mut terminal) = attached_again_as(&h, gate(), prepare).await;
        // The others wait until the program has taken the first.
        prompt(&mut terminal, "one").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let (h, mut terminal) = attached_again(&h, gate()).await;
        hears_all(&mut terminal, &["two", "three"]).await;
        assert!(has_said(&h, &["not clear", "@helper"]), "{:?}", h.replies());
    }
}
