//! What contacts reach while the owner's session runs without approvals.

use std::time::Duration;

use push_sdk::{ContactState, InboundPolicy, UserId};

use crate::actions::ActionCode;
use crate::backend::{
    Answer, BackendEvent, BackendRequest, CommandReply, ContactId, ErrorKind, RequestKind,
    Responder, Restored, Started, TaskStatus, TurnSource,
};
use crate::core::PRIVATE;
use crate::core::tests::{Harness, settle};
use crate::core::voice_tests::{call_action, contact_voice};
use crate::test_backend::error;

mod default_bypass_notes_tests;
mod default_bypass_tests;
mod ending_tests;

/// The owner hears of lost texts at most once in this time.
const HOUR: Duration = Duration::from_secs(3_600);
const BYPASS: &str = "command SetPermissionMode(bypassPermissions)";
const DEFAULT: &str = "command SetPermissionMode(default)";

/// A running agent open to its contacts, and one of them.
async fn started() -> (Harness, UserId) {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.start();
    h.backend.wait_for("start", 1).await;
    settle().await;
    (h, alice)
}

/// The owner asks for bypass and approves the card.
async fn approve_bypass(h: &Harness) {
    let cards = h.cards().len();
    h.messenger.owner_says("/mode bypass");
    let card = h.card(cards + 1).await;
    h.messenger.answer(card, &["approve"]);
    settle().await;
}

async fn owner_says(h: &Harness, text: &str) {
    h.messenger.owner_says(text);
    settle().await;
}

/// Alice writes `text`; whether the backend got it.
async fn reaches(h: &Harness, alice: UserId, text: &str) -> bool {
    h.messenger.says(alice, text);
    settle().await;
    h.count(&format!("contact {alice} {text}")) > 0
}

fn said(h: &Harness, text: &str) -> bool {
    h.replies().iter().any(|reply| reply.contains(text))
}

/// A backend that started with `settings` restored, as process `engine`.
fn restored(engine: &str, settings: &[&str]) -> Started {
    Started {
        session_id: "session-1".into(),
        engine_instance: Some(engine.into()),
        version: None,
        restored: Some(Restored {
            settings: settings.iter().map(|name| (*name).to_owned()).collect(),
            ..Restored::default()
        }),
    }
}

fn exited() -> BackendEvent {
    BackendEvent::Exited {
        reason: "gone".into(),
    }
}

#[tokio::test(start_paused = true)]
async fn without_approvals_a_contact_s_text_is_held_back_counted_and_never_runs_later() {
    let (h, alice) = started().await;
    approve_bypass(&h).await;
    assert!(said(&h, "Approvals are off until /new."));
    assert!(!reaches(&h, alice, "one").await);
    owner_says(&h, "/status").await;
    assert!(said(&h, "Contacts: held back"), "{:?}", h.replies());
    h.messenger.says(alice, "/status");
    settle().await;
    let told = h.messenger.calls();
    let told = format!("{told:?}");
    assert!(
        told.contains("Test: 1.0"),
        "a contact's /status still works"
    );
    assert!(!told.contains(PRIVATE), "nothing false to the contact");
    owner_says(&h, "mine").await;
    assert_eq!(h.count("prompt mine"), 1, "the owner's texts still work");

    owner_says(&h, "/mode default").await;
    tokio::time::sleep(HOUR).await;
    assert_eq!(h.count("contact"), 0, "the old text does not run later");
    let note = h
        .replies()
        .into_iter()
        .find(|text| text.contains("1 from @alice"));
    let note = note.expect("the owner hears of it");
    assert!(note.contains("without your approval"), "{note}");
    assert!(reaches(&h, alice, "two").await);
}

#[tokio::test(start_paused = true)]
async fn texts_are_held_back_from_the_owner_s_approval_on() {
    let (h, alice) = started().await;
    let release = h.backend.hold_next_command();
    approve_bypass(&h).await;
    h.backend.wait_for(BYPASS, 1).await;
    assert!(!reaches(&h, alice, "one").await);
    drop(release);
    settle().await;
    assert!(!reaches(&h, alice, "two").await);
}

#[tokio::test(start_paused = true)]
async fn a_change_without_a_clear_answer_counts_as_approvals_off() {
    let (h, alice) = started().await;
    h.backend
        .next_command(Err(error("session/setPermissionMode", ErrorKind::Other)));
    approve_bypass(&h).await;
    assert!(!reaches(&h, alice, "one").await);
    h.backend
        .next_command(Err(error("session/setPermissionMode", ErrorKind::Other)));
    owner_says(&h, "/mode default").await;
    assert!(!reaches(&h, alice, "two").await);
    owner_says(&h, "/mode default").await;
    assert!(reaches(&h, alice, "three").await);
}

#[tokio::test(start_paused = true)]
async fn a_change_that_outlives_its_session_is_taken_back_before_texts_go_on() {
    for answer in [
        Ok(CommandReply {
            text: String::new(),
            session: None,
        }),
        Err(error("session/setPermissionMode", ErrorKind::Other)),
    ] {
        let (h, alice) = started().await;
        let release = h.backend.hold_next_command();
        h.backend.next_command(answer);
        approve_bypass(&h).await;
        owner_says(&h, "/new").await;
        h.reply_containing("New session").await;
        assert!(!reaches(&h, alice, "one").await);
        let back = h.backend.hold_next_command();
        drop(release);
        h.backend.wait_for(DEFAULT, 1).await;
        assert!(!reaches(&h, alice, "two").await);
        drop(back);
        settle().await;
        assert!(reaches(&h, alice, "three").await);
    }
}

#[tokio::test(start_paused = true)]
async fn approvals_that_stay_off_over_a_restart_or_a_resume_keep_texts_out() {
    let (h, alice) = started().await;
    approve_bypass(&h).await;
    owner_says(&h, "/resume s-7").await;
    h.reply_containing("Resumed session s-7.").await;
    assert!(!reaches(&h, alice, "one").await);
    h.backend.emit(exited());
    h.backend.wait_for("start", 3).await;
    settle().await;
    assert!(!reaches(&h, alice, "two").await);
    owner_says(&h, "/new").await;
    assert!(reaches(&h, alice, "three").await);
}

#[tokio::test(start_paused = true)]
async fn approvals_stay_on_while_a_contact_s_text_is_in_the_running_turn() {
    let (h, alice) = started().await;
    let end = h.backend.hold_next_contact_turn();
    assert!(reaches(&h, alice, "one").await);
    h.backend.turn_started(TurnSource::Prompt);
    approve_bypass(&h).await;
    assert!(said(&h, "Approvals stay on: "), "{:?}", h.replies());
    assert_eq!(h.count(BYPASS), 0);
    h.backend.turn_ended(false);
    drop(end);
    settle().await;
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 1);
}

#[tokio::test(start_paused = true)]
async fn a_text_steered_into_the_owner_s_turn_counts_until_the_turn_ends() {
    let (h, alice) = started().await;
    h.backend.turn_started(TurnSource::Prompt);
    assert!(reaches(&h, alice, "one").await);
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 0);
    h.backend.turn_ended(false);
    settle().await;
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 1);
}

#[tokio::test(start_paused = true)]
async fn a_background_task_of_a_contact_s_turn_keeps_approvals_on_until_it_ends() {
    let (h, alice) = started().await;
    let task = |id: &str| BackendEvent::TaskStarted {
        id: id.into(),
        description: "work".into(),
        background: true,
    };
    h.backend.emit(task("owner"));
    h.backend.turn_started(TurnSource::Prompt);
    assert!(reaches(&h, alice, "one").await);
    h.backend.emit(task("alice"));
    h.backend.turn_ended(false);
    settle().await;
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 0);
    h.backend.emit(BackendEvent::TaskCompleted {
        id: "alice".into(),
        description: "work".into(),
        status: TaskStatus::Completed,
        background: true,
        report: None,
    });
    settle().await;
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 1, "the owner's own task does not count");
}

#[tokio::test(start_paused = true)]
async fn a_goal_keeps_texts_out_until_it_is_cleared_and_its_turn_ended() {
    let (h, alice) = started().await;
    owner_says(&h, "/goal ship it").await;
    assert!(said(&h, "While a goal is set"), "{:?}", h.replies());
    assert!(!reaches(&h, alice, "one").await);
    owner_says(&h, "/resume s-7").await;
    assert!(
        !reaches(&h, alice, "two").await,
        "the process keeps its goal"
    );
    h.backend.turn_started(TurnSource::Prompt);
    owner_says(&h, "/goal").await;
    assert!(!reaches(&h, alice, "three").await, "its turn still runs");
    h.backend.turn_ended(false);
    settle().await;
    assert!(reaches(&h, alice, "four").await);
    owner_says(&h, "/goal ship it").await;
    owner_says(&h, "/goal").await;
    assert!(reaches(&h, alice, "five").await, "cleared with no turn");
}

#[tokio::test(start_paused = true)]
async fn no_goal_is_set_while_a_contact_s_text_is_at_work() {
    let (h, alice) = started().await;
    h.backend.turn_started(TurnSource::Prompt);
    assert!(reaches(&h, alice, "one").await);
    owner_says(&h, "/goal ship it").await;
    assert!(said(&h, "The goal is not set: "), "{:?}", h.replies());
    assert_eq!(h.count("command SetGoal"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_goal_from_the_start_or_restored_keeps_texts_out() {
    let (h, alice) = started().await;
    h.backend.next_start(Ok(restored("engine-2", &["goal"])));
    h.backend.emit(exited());
    h.backend.wait_for("start", 2).await;
    settle().await;
    assert!(!reaches(&h, alice, "one").await);
    h.backend.next_start(Ok(restored("engine-3", &["model"])));
    h.backend.emit(exited());
    h.backend.wait_for("start", 3).await;
    settle().await;
    assert!(reaches(&h, alice, "two").await);
    h.backend.set_starts_with_goal(true);
    h.backend.emit(exited());
    h.backend.wait_for("start", 4).await;
    settle().await;
    assert!(!reaches(&h, alice, "three").await);
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_an_open_question_is_held_back_too() {
    let (h, alice) = started().await;
    let (responder, answer) = Responder::new();
    let kind = RequestKind::Question {
        question: "Which one?".into(),
        options: Vec::new(),
        multi_select: false,
        allow_free_text: true,
    };
    h.backend.emit(BackendEvent::ContactRequest {
        contact: ContactId(alice.to_string()),
        request: BackendRequest {
            kind,
            is_cut: false,
            responder,
        },
    });
    settle().await;
    approve_bypass(&h).await;
    h.messenger.says(alice, "rm -rf");
    settle().await;
    assert_eq!(answer.await.unwrap(), Answer::Decline);
    assert_eq!(h.count("contact"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_call_with_a_contact_and_approvals_off_exclude_each_other() {
    let (v, bob) = contact_voice().await;
    let call = call_action(&v, "@bob", None);
    let ringing = v.dialed(1).await;
    assert_eq!(call.await.unwrap().code, ActionCode::Done);
    approve_bypass(&v.h).await;
    assert_eq!(v.h.count(BYPASS), 0, "a call to @bob runs: {bob}");
    ringing.end(push_sdk::CallEndReason::Missed);
    v.until("the end", || v.call_info().is_none()).await;
    approve_bypass(&v.h).await;
    assert_eq!(v.h.count(BYPASS), 1);
    let refused = call_action(&v, "@bob", None).await.unwrap();
    assert_eq!(refused.code, ActionCode::Unavailable);
    assert!(refused.detail.contains("held back"), "{}", refused.detail);
    assert_eq!(v.phone.dialed().len(), 1);
}
