//! Background messages that wait for the end of a text: none is passed over, whatever happens
//! meanwhile.

use std::sync::Arc;
use std::time::Duration;

use push_bridge_control::PauseParams;
use push_sdk::{ConnectionState, Event, SdkError};

use super::tests::{Harness, exited, settle};
use crate::backend::{BackendEvent, PendingMessages, TurnSource};
use crate::control::Action;

async fn seconds(count: u64) {
    tokio::time::sleep(Duration::from_secs(count)).await;
}

fn says(h: &Harness, cursor: u64, urgent: bool) {
    h.backend.emit(BackendEvent::AgentMessage {
        cursor,
        label: "Build".into(),
        text: format!("message {cursor}"),
        urgent,
    });
}

fn pending(cursors: &[u64]) -> PendingMessages {
    let message = |cursor: &u64| (*cursor, "Build".into(), format!("message {cursor}"));
    PendingMessages {
        messages: cursors.iter().map(message).collect(),
        lost: false,
    }
}

/// A text runs, and message 1 waits for its end.
async fn with_one_waiting() -> Harness {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    h.backend.text("It ");
    seconds(3).await;
    says(&h, 1, false);
    settle().await;
    assert_eq!(h.messenger.chat(), ["It "]);
    assert_eq!(cursor(&h), None, "it is not shown");
    h
}

fn cursor(h: &Harness) -> Option<u64> {
    h.state.get().agent_message_cursor
}

/// The messages in the chat, by their numbers.
fn messages(h: &Harness) -> Vec<String> {
    let chat = h.messenger.chat().into_iter();
    chat.filter_map(|text| text.strip_prefix("message ").map(str::to_owned))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn what_waits_comes_before_an_urgent_message() {
    let h = with_one_waiting().await;
    says(&h, 2, true);
    settle().await;
    assert_eq!(h.messenger.chat(), ["It ", "message 1", "message 2"]);
    h.backend.text("runs.");
    says(&h, 3, false);
    h.backend.turn_ended(false);
    h.idle().await;
    assert_eq!(
        h.messenger.chat()[3..],
        ["runs.".to_owned(), "message 3".to_owned()]
    );
    assert_eq!(cursor(&h), Some(3));
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_neither_loses_nor_repeats_what_waits() {
    let h = with_one_waiting().await;
    says(&h, 3, false);
    h.backend.set_pending(pending(&[1, 2, 3, 4]));
    for state in [ConnectionState::Connecting, ConnectionState::Connected] {
        h.messenger.inject(Event::ConnectionStateChanged(state));
    }
    settle().await;
    assert_eq!(h.messenger.chat(), ["It "], "it cuts no sentence");
    h.backend.text("runs.");
    h.backend.turn_ended(false);
    h.idle().await;
    assert_eq!(
        h.messenger.chat(),
        [
            "It runs.",
            "message 1",
            "message 2",
            "message 3",
            "message 4"
        ]
    );
}

/// Every end of a text shows it, also those that do not come from the agent.
#[tokio::test(start_paused = true)]
async fn it_comes_with_each_end_of_the_turn() {
    for end in ["/stop", "/new", "exit", "restart"] {
        let h = with_one_waiting().await;
        match end {
            "exit" => h.backend.emit(exited()),
            "restart" => drop(h.call(Action::RestartBackend).await),
            command => {
                h.messenger.owner_says(command);
                h.backend.wait_for("interrupt", 1).await;
                h.backend.turn_ended(true);
            }
        }
        seconds(5).await;
        assert_eq!(messages(&h), ["1"], "{end}");
    }
}

/// The backend keeps what was not shown yet, and gives it again after the upgrade.
#[tokio::test(start_paused = true)]
async fn it_is_shown_before_the_backend_prepares_an_upgrade() {
    let h = with_one_waiting().await;
    let hub = h.hub.clone();
    let pause = PauseParams {
        reason: None,
        drain_timeout_ms: None,
    };
    let asked = tokio::spawn(async move { hub.call(Action::Pause(pause)).await });
    h.backend.wait_for("prepare", 1).await;
    assert_eq!(messages(&h), ["1"]);
    let calls = h.backend.calls();
    let prepare = calls.iter().find(|call| call.starts_with("prepare"));
    assert!(
        prepare.expect("asked").contains("delivered=1"),
        "{prepare:?}"
    );
    asked.abort();
}

#[tokio::test(start_paused = true)]
async fn a_bridge_that_stops_shows_it_once_and_a_killed_one_gets_it_again() {
    for is_killed in [false, true] {
        let mut h = with_one_waiting().await;
        if is_killed {
            h.run.take().expect("running").abort();
        } else {
            h.stop().await.expect("a clean stop");
        }
        let mut next = Harness::new();
        next.state = Arc::clone(&h.state);
        next.backend.set_pending(pending(&[1]));
        next.start();
        next.backend.wait_for("pending", 1).await;
        settle().await;
        let shown = [messages(&h), messages(&next)];
        let (now, later) = (vec!["1".to_owned()], Vec::new());
        let wanted = if is_killed {
            [later, now]
        } else {
            [now, later]
        };
        assert_eq!(shown, wanted, "killed: {is_killed}");
    }
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_stored_now_is_not_passed_over() {
    let h = Harness::started().await;
    let full = || SdkError::Storage("the disk is full".into());
    for is_urgent in [false, true] {
        let first = cursor(&h).unwrap_or(0) + 1;
        h.messenger.fail_next("send_rich", full());
        h.messenger.fail_next("send_rich", full());
        says(&h, first, is_urgent);
        says(&h, first + 1, is_urgent);
        seconds(3).await;
        assert_eq!(cursor(&h), Some(first + 1));
    }
    assert_eq!(messages(&h), ["1", "2", "3", "4"]);
}
