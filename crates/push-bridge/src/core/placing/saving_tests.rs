//! What is logged while `state.json` cannot be written.

use std::path::PathBuf;
use std::time::Duration;

use push_sdk::{ContactState, InboundPolicy, SdkError};

use crate::core::tests::{Harness, settle};
use crate::state::State;
use crate::test_logs::CapturedLogs;

const TICK: Duration = Duration::from_millis(500);

/// A contact's text that waits while the server is `away` for so many questions, so that
/// each tick has a place to note.
async fn waiting_text(away: usize) -> (Harness, PathBuf) {
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.messenger.conversation_with(alice);
    h.start();
    settle().await;
    // A folder where the temporary file goes: no write gets through.
    let blocker = h.root.parent().unwrap().join("state.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    for _ in 0..away {
        h.messenger.next_kind(Err(SdkError::Offline));
    }
    h.messenger.says(alice, "one");
    (h, blocker)
}

pub(in crate::core) fn count(captured: &CapturedLogs, event: &str) -> usize {
    let logs = captured.text();
    let wanted = format!("\"{event}\"");
    logs.lines().filter(|line| line.contains(&wanted)).count()
}

#[tokio::test(start_paused = true)]
async fn a_state_file_that_cannot_be_written_is_logged_once_and_its_return_once() {
    let captured = CapturedLogs::start("info");
    let (_h, blocker) = waiting_text(20).await;
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(count(&captured, "state_save_works"), 0);

    std::fs::remove_dir(&blocker).unwrap();
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(count(&captured, "state_save_works"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_second_fault_is_logged_also_when_the_first_had_nothing_left_to_write() {
    let captured = CapturedLogs::start("info");
    // The server is away for a moment only: the text is handled while the file is blocked.
    let (h, blocker) = waiting_text(2).await;
    tokio::time::sleep(20 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);

    std::fs::remove_dir(&blocker).unwrap();
    tokio::time::sleep(2 * TICK).await;
    std::fs::create_dir(&blocker).unwrap();
    for _ in 0..20 {
        h.messenger.next_kind(Err(SdkError::Offline));
    }
    let alice = h.messenger.add_user("bob", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.messenger.conversation_with(alice);
    h.messenger.says(alice, "two");
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 2);
}

#[tokio::test(start_paused = true)]
async fn lost_texts_that_cannot_be_marked_as_told_are_logged_once_and_told_once() {
    let captured = CapturedLogs::start("info");
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    // Lost and saved, not told yet; from now on no write gets through.
    let lost = |state: &mut State| {
        let sender = uuid::Uuid::from_u128(7).to_string();
        state.unhandled.lost.insert(sender, 2);
    };
    h.state.update(lost).unwrap();
    let blocker = h.root.parent().unwrap().join("state.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let notes = |h: &Harness| {
        let replies = h.replies().into_iter();
        replies
            .filter(|reply| reply.starts_with("Texts that did not reach"))
            .count()
    };

    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(notes(&h), 0, "not told before it is marked");

    std::fs::remove_dir(&blocker).unwrap();
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(notes(&h), 1);
}
