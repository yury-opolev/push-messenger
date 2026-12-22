//! What is logged while `state.json` cannot be written.

use std::path::PathBuf;
use std::time::Duration;

use push_sdk::{ContactState, InboundPolicy, SdkError};

use crate::core::tests::{Harness, settle};
use crate::core::voice_tests::Captured;

const TICK: Duration = Duration::from_millis(500);

/// A contact's text that waits, so that each tick has a place to note.
async fn waiting_text_with_a_blocked_state_file() -> (Harness, PathBuf) {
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
    for _ in 0..20 {
        h.messenger.next_kind(Err(SdkError::Offline));
    }
    h.messenger.says(alice, "one");
    (h, blocker)
}

fn count(captured: &Captured, event: &str) -> usize {
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let wanted = format!("\"{event}\"");
    logs.lines().filter(|line| line.contains(&wanted)).count()
}

/// Takes this thread's log lines into `captured` while the result lives.
///
/// With only one subscriber alive, tracing asks the thread that meets a log line first
/// whether anybody wants it. Another test's thread has none, and its "never" would be
/// kept for all threads. The second subscriber makes tracing ask every one of them.
fn capture(captured: &Captured) -> (tracing::Dispatch, tracing::subscriber::DefaultGuard) {
    let info = || tracing_subscriber::EnvFilter::new("info");
    let second = tracing::Dispatch::new(crate::logging::subscriber(std::io::sink, info()));
    let captured = captured.clone();
    let guard = tracing::subscriber::set_default(crate::logging::subscriber(
        move || captured.clone(),
        info(),
    ));
    (second, guard)
}

#[tokio::test(start_paused = true)]
async fn a_state_file_that_cannot_be_written_is_logged_once_and_its_return_once() {
    let captured = Captured::default();
    let _capture = capture(&captured);
    let (_h, blocker) = waiting_text_with_a_blocked_state_file().await;
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(count(&captured, "state_save_works"), 0);

    std::fs::remove_dir(&blocker).unwrap();
    tokio::time::sleep(10 * TICK).await;
    assert_eq!(count(&captured, "state_save_failed"), 1);
    assert_eq!(count(&captured, "state_save_works"), 1);
}
