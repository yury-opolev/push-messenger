//! What the owner reads about contacts and approvals, and how each state ends.

use std::time::Duration;

use super::{BYPASS, HOUR, approve_bypass, owner_says, reaches, restored, said, started};
use crate::backend::{ErrorKind, TurnSource};
use crate::core::tests::{Harness, settle};
use crate::messenger::{param, template};
use crate::test_backend::error;

/// The details of the last card.
fn card_details(h: &Harness) -> String {
    let sent = h.messenger.sent_rich();
    let cards = sent.iter().map(|(_, body)| body);
    let card = cards
        .rev()
        .find(|body| template(body).starts_with("agent.approval@"));
    param(card.expect("a card"), "details").unwrap()
}

/// The owner asks for bypass and rejects the card: what it said.
pub(super) async fn asked_for_bypass(h: &Harness) -> String {
    owner_says(h, "/mode bypass").await;
    let details = card_details(h);
    owner_says(h, "no").await;
    details
}

#[tokio::test(start_paused = true)]
async fn the_card_says_that_the_conversation_holds_contacts_texts_until_new() {
    let (h, alice) = started().await;
    let details = asked_for_bypass(&h).await;
    assert!(!details.contains("texts from contacts"), "{details}");
    assert!(details.contains("/schedule list"), "{details}");
    assert!(reaches(&h, alice, "one").await);
    let details = asked_for_bypass(&h).await;
    assert!(details.contains("holds texts from contacts"), "{details}");
    assert!(details.contains("Send /new first"), "{details}");
    owner_says(&h, "/new").await;
    let details = asked_for_bypass(&h).await;
    assert!(!details.contains("texts from contacts"), "{details}");
    owner_says(&h, "/resume s-7").await;
    let details = asked_for_bypass(&h).await;
    assert!(
        details.contains("may hold texts from contacts"),
        "{details}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_conversation_from_an_earlier_run_may_hold_contacts_texts() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    let folder = crate::core::folder_key(&h.work);
    let store = |state: &mut crate::state::State| state.sessions.insert(folder, "s-9".into());
    h.state.update(store).unwrap();
    h.start();
    settle().await;
    let details = asked_for_bypass(&h).await;
    assert!(
        details.contains("may hold texts from contacts"),
        "{details}"
    );
}

#[tokio::test(start_paused = true)]
async fn new_ends_a_goal_and_says_what_ended() {
    let (h, alice) = started().await;
    owner_says(&h, "/goal ship it").await;
    assert!(said(&h, "/goal without text"), "{:?}", h.replies());
    owner_says(&h, "/new").await;
    assert!(
        said(&h, "goal, tasks and in-memory schedules"),
        "{:?}",
        h.replies()
    );
    assert!(reaches(&h, alice, "one").await);
}

#[tokio::test(start_paused = true)]
async fn a_goal_on_its_way_counts_also_when_a_clearing_is_answered_first() {
    let (h, alice) = started().await;
    let release = h.backend.hold_next_command();
    owner_says(&h, "/goal ship it").await;
    owner_says(&h, "/goal").await;
    assert!(!reaches(&h, alice, "one").await);
    drop(release);
    settle().await;
    assert!(!reaches(&h, alice, "two").await, "it was set last");
}

#[tokio::test(start_paused = true)]
async fn the_owner_reads_how_to_end_each_state() {
    let (h, alice) = started().await;
    h.backend.turn_started(TurnSource::Prompt);
    assert!(reaches(&h, alice, "one").await);
    approve_bypass(&h).await;
    for words in ["/stop", "/task stop <id>", "\"Only me\""] {
        assert!(said(&h, words), "{words}: {:?}", h.replies());
    }
    h.backend.turn_ended(false);
    h.backend
        .next_command(Err(error("session/setPermissionMode", ErrorKind::Other)));
    approve_bypass(&h).await;
    assert_eq!(h.count(BYPASS), 1);
    assert!(said(&h, "held back until you send /mode default"));
    owner_says(&h, "/status").await;
    assert!(
        said(&h, "To end this, send /mode default."),
        "{:?}",
        h.replies()
    );
    assert!(!reaches(&h, alice, "two").await);
    tokio::time::sleep(HOUR + Duration::from_secs(1)).await;
    assert!(
        said(&h, "If approvals are off, end that first"),
        "{:?}",
        h.replies()
    );
    owner_says(&h, "/mode default").await;
    owner_says(&h, "/goal ship it").await;
    owner_says(&h, "/status").await;
    assert!(said(&h, "To end this, send /goal without text."));
}

#[tokio::test(start_paused = true)]
async fn a_restored_goal_is_named_in_status() {
    let (h, _) = started().await;
    h.backend.next_start(Ok(restored("engine-9", &["goal"])));
    h.backend.emit(super::exited());
    h.backend.wait_for("start", 2).await;
    settle().await;
    owner_says(&h, "/status").await;
    assert!(said(&h, "To end this, send /goal without text."));
}
