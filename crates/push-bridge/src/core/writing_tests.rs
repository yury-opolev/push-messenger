//! A turn in the chat: a sequence of messages in the order of what happened, and only the newest
//! one is ever edited.

use std::time::Duration;

use push_sdk::{ConnectionState, Event};

use super::tests::{Harness, permission, settle};
use crate::actions::{Action, ActionRequest};
use crate::backend::{BackendEvent, TaskStatus, TextFormat, TurnSource};

async fn in_a_turn() -> Harness {
    let h = Harness::started().await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    h
}

fn starts(h: &Harness, id: &str, target: &str) {
    h.backend.emit(BackendEvent::ToolStarted {
        id: id.into(),
        tool: "Bash".into(),
        target: target.into(),
        task: None,
    });
}

fn finishes(h: &Harness, id: &str, failed: bool) {
    h.backend.emit(BackendEvent::ToolFinished {
        id: id.into(),
        failed,
    });
}

async fn seconds(count: u64) {
    tokio::time::sleep(Duration::from_secs(count)).await;
}

async fn ended(h: &Harness) -> Vec<String> {
    h.backend.turn_ended(false);
    h.idle().await;
    seconds(5).await;
    assert_eq!(h.messenger.edited_above(), Vec::<String>::new());
    h.messenger.chat()
}

#[tokio::test(start_paused = true)]
async fn what_the_agent_writes_after_a_text_of_the_owner_stands_below_it() {
    let h = in_a_turn().await;
    h.backend.text("I look at the parser first.");
    seconds(3).await;
    h.messenger.owner_says("and the tests too");
    h.backend.wait_for("steer and the tests too", 1).await;
    for part in [" The parser", " is fine.", " Now the tests."] {
        h.backend.text(part);
        seconds(3).await;
    }
    assert_eq!(
        ended(&h).await,
        [
            "I look at the parser first.",
            "> and the tests too",
            "The parser is fine. Now the tests.",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_second_text_of_the_owner_closes_the_next_message_too() {
    let h = in_a_turn().await;
    h.backend.text("One. ");
    seconds(3).await;
    h.messenger.owner_says("a");
    settle().await;
    h.backend.text("Two. ");
    seconds(3).await;
    h.messenger.owner_says("b");
    settle().await;
    h.backend.text("Three. ");
    seconds(3).await;
    h.backend.text("Four.");
    assert_eq!(
        ended(&h).await,
        ["One. ", "> a", "Two. ", "> b", "Three. Four."]
    );
}

#[tokio::test(start_paused = true)]
async fn texts_and_steps_stand_in_the_order_they_came() {
    let h = in_a_turn().await;
    h.backend.text("Let me look.");
    for id in ["a", "b"] {
        starts(&h, id, id);
        finishes(&h, id, false);
    }
    h.backend.text("Found it.");
    starts(&h, "c", "c");
    finishes(&h, "c", true);
    h.backend.text("Done.");
    assert_eq!(
        ended(&h).await,
        [
            "Let me look.",
            "2 steps [Bash a done, Bash b done]",
            "Found it.",
            "1 step, 1 failed [Bash c failed]",
            "Done.",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_long_text_grows_in_one_message() {
    let h = in_a_turn().await;
    for count in 0..30 {
        h.backend.text(&format!("word{count} "));
        seconds(1).await;
    }
    assert!(h.messenger.chat()[0].contains("word20"), "it grows live");
    let edits = h.messenger.edits().len();
    assert!((12..=15).contains(&edits), "{edits}");
    let chat = ended(&h).await;
    assert_eq!(chat.len(), 1);
    assert!(chat[0].ends_with("word29 "));
}

#[tokio::test(start_paused = true)]
async fn a_message_inside_a_code_fence_leaves_two_whole_fences() {
    let mut h = Harness::new();
    h.backend.set_text_format(TextFormat::Markdown);
    h.start();
    h.backend.wait_for("start", 1).await;
    h.backend.turn_started(TurnSource::Prompt);
    h.backend.text("Here:\n\n```rust\nfn a() {}\nfn b() {}\n");
    h.backend.text("fn c() {}\n");
    seconds(3).await;
    h.messenger.owner_says("wait");
    settle().await;
    h.backend.text("fn d() {}\n```\nThat is it.");
    assert_eq!(
        ended(&h).await,
        [
            "Here:\n\n```rust\nfn a() {}\nfn b() {}\nfn c() {}\n```",
            "> wait",
            "```rust\nfn d() {}\n```\nThat is it.",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_running_step_is_not_in_the_chat_and_comes_below_what_was_written_meanwhile() {
    let h = in_a_turn().await;
    starts(&h, "a", "date");
    finishes(&h, "a", false);
    starts(&h, "b", "cargo test");
    seconds(3).await;
    assert_eq!(h.messenger.chat(), ["1 step [Bash date done]"]);
    h.messenger.owner_says("how long?");
    settle().await;
    finishes(&h, "b", false);
    assert_eq!(
        ended(&h).await,
        [
            "1 step [Bash date done]",
            "> how long?",
            "1 step [Bash cargo test done]",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_shows_the_running_step_as_failed_and_says_so_below() {
    let h = in_a_turn().await;
    h.backend.text("Building.");
    starts(&h, "a", "cargo build");
    settle().await;
    h.backend.turn_ended(true);
    h.idle().await;
    assert_eq!(
        h.messenger.chat(),
        [
            "Building.",
            "1 step, 1 failed [Bash cargo build failed]",
            "(stopped)",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_error_a_task_and_a_background_message_are_messages_of_their_own() {
    let h = in_a_turn().await;
    h.backend.text("Working.");
    h.backend.emit(BackendEvent::Error("overloaded".into()));
    h.backend.text("Again.");
    starts(&h, "a", "date");
    h.backend.emit(BackendEvent::TaskCompleted {
        id: "t".into(),
        description: "Lint".into(),
        status: TaskStatus::Failed,
        background: true,
        report: None,
    });
    h.backend.emit(BackendEvent::AgentMessage {
        cursor: 1,
        label: "Build".into(),
        text: "ready".into(),
        urgent: false,
    });
    finishes(&h, "a", false);
    assert_eq!(
        ended(&h).await,
        [
            "Working.",
            "overloaded",
            "Again.",
            "Task Lint failed.",
            "ready",
            "1 step [Bash date done]",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_turn_without_output_sends_nothing() {
    let h = in_a_turn().await;
    seconds(5).await;
    assert!(
        !h.messenger.activities().is_empty(),
        "the activity shows it"
    );
    assert_eq!(ended(&h).await, Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn the_answer_to_a_command_closes_the_message_above_it() {
    let h = in_a_turn().await;
    h.backend.text("Thinking about it.");
    seconds(3).await;
    h.messenger.owner_says("/status");
    h.reply_containing("Session").await;
    h.backend.text(" It works.");
    let chat = ended(&h).await;
    assert_eq!((chat.len(), chat[0].as_str()), (4, "Thinking about it."));
    assert_eq!(chat[3], "It works.");
}

#[tokio::test(start_paused = true)]
async fn the_text_before_a_card_is_whole_above_it() {
    let h = in_a_turn().await;
    h.backend.text("Let me check");
    settle().await;
    h.backend.text(" the time.");
    starts(&h, "a", "date");
    let answer = h.backend.request(permission());
    let card = h.card(1).await;
    h.messenger.answer(card, &["approve"]);
    answer.await.expect("an answer");
    finishes(&h, "a", false);
    h.backend.text("Noon.");
    let chat = ended(&h).await;
    assert_eq!(
        chat[..2],
        ["Let me check the time.", "card agent.approval@1"]
    );
    assert!(chat[2].starts_with("> "), "the answer is a message too");
    assert_eq!(chat[3..], ["1 step [Bash date done]", "Noon."]);
}

#[tokio::test(start_paused = true)]
async fn a_text_that_ends_is_followed_by_a_message_of_its_own() {
    let h = in_a_turn().await;
    for text in ["Let me look.", "Found it."] {
        h.backend.text(text);
        h.backend.emit(BackendEvent::TextEnded);
    }
    assert_eq!(ended(&h).await, ["Let me look.", "Found it."]);
    h.backend.emit(BackendEvent::TextEnded);
    settle().await;
    let last = h.messenger.activities().pop().expect("an activity");
    assert_eq!(last.0, push_sdk::ActivityState::Idle, "no turn begins");
}

#[tokio::test(start_paused = true)]
async fn an_image_of_the_agent_closes_the_message_above_it() {
    let h = in_a_turn().await;
    std::fs::write(h.work.join("a.png"), crate::images::tests::png()).expect("an image");
    h.backend.text("Here is the picture.");
    seconds(3).await;
    let (reply, sent) = tokio::sync::oneshot::channel();
    let action = Action::SendImage {
        path: "a.png".into(),
        caption: None,
    };
    h.backend
        .emit(BackendEvent::Action(ActionRequest { action, reply }));
    h.messenger
        .wait_until("an image", |_| !h.messenger.sent_images().is_empty())
        .await;
    h.backend.text(" It shows the parser.");
    sent.await.expect("a result");
    assert_eq!(
        ended(&h).await,
        ["Here is the picture.", "sent: ", "It shows the parser."]
    );
}

#[tokio::test(start_paused = true)]
async fn a_picture_of_the_owner_closes_the_message_before_it_is_loaded() {
    let h = in_a_turn().await;
    h.backend.text("One.");
    seconds(3).await;
    let download = h.messenger.hold_next_download();
    let picture = ("image/png", crate::images::tests::png());
    h.messenger.owner_sends_images("look", &[picture]);
    settle().await;
    h.backend.text(" Two.");
    seconds(3).await;
    assert_eq!(h.messenger.chat(), ["One.", "> look", "Two."]);
    drop(download);
    assert_eq!(ended(&h).await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_edited_until_the_server_has_the_last_edit() {
    let h = in_a_turn().await;
    h.backend.text("One. ");
    seconds(3).await;
    h.messenger.hold_outcomes();
    for text in ["Two. ", "Three. "] {
        h.backend.text(text);
        seconds(3).await;
    }
    assert_eq!(h.messenger.chat(), ["One. Two. "]);
    h.messenger.owner_says("stop there");
    seconds(1).await;
    assert_eq!(
        h.messenger.chat(),
        ["One. Two. ", "> stop there", "Three. "],
        "what was on its way stays above"
    );
    assert_eq!(h.messenger.edited_above(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn nothing_is_edited_while_the_connection_is_away() {
    let h = in_a_turn().await;
    h.backend.text("One.");
    seconds(3).await;
    let away = ConnectionState::Reconnecting {
        attempt: 1,
        retry_in_ms: 1_000,
    };
    h.messenger.inject(Event::ConnectionStateChanged(away));
    settle().await;
    h.backend.text(" Two.");
    h.backend.turn_ended(false);
    seconds(5).await;
    assert_eq!(h.messenger.chat(), ["One."]);
    let back = Event::ConnectionStateChanged(ConnectionState::Connected);
    h.messenger.inject(back);
    settle().await;
    assert_eq!(h.messenger.chat(), ["One. Two."]);
}

#[tokio::test(start_paused = true)]
async fn a_hundred_steps_between_texts_lose_nothing_and_leave_room_for_what_must_go_out() {
    let h = in_a_turn().await;
    let mut wanted = Vec::new();
    for count in 0..100 {
        let id = count.to_string();
        h.backend.text(&format!("Text number {count}."));
        starts(&h, &id, &id);
        tokio::time::sleep(Duration::from_millis(100)).await;
        finishes(&h, &id, false);
        tokio::time::sleep(Duration::from_millis(100)).await;
        wanted.push(format!("Text number {count}."));
        wanted.push(format!("1 step [Bash {id} done]"));
    }
    assert_eq!(ended(&h).await, wanted);
}

#[tokio::test(start_paused = true)]
async fn a_call_says_two_texts_as_two_sentences_and_each_once() {
    let v = super::voice_tests::Voice::new().await;
    let _call = v.call().await;
    v.h.backend.turn_started(TurnSource::Prompt);
    for text in ["I look at the parser.", "It is fine."] {
        v.h.backend.text(text);
        v.h.backend.emit(BackendEvent::TextEnded);
    }
    v.h.backend.turn_ended(false);
    v.until_said("It is fine.").await;
    assert_eq!(v.spoken()[1..], ["I look at the parser.", "It is fine."]);
}

/// The turn is over, and its last words wait for the server's word on an edit.
async fn with_waiting_words() -> Harness {
    let h = in_a_turn().await;
    h.backend.text("One. ");
    seconds(3).await;
    h.messenger.hold_outcomes();
    for text in ["Two. ", "Three."] {
        h.backend.text(text);
        seconds(3).await;
    }
    h.backend.turn_ended(false);
    h.idle().await;
    assert_eq!(h.messenger.chat(), ["One. Two. "]);
    h
}

#[tokio::test(start_paused = true)]
async fn the_last_words_go_out_as_the_bridge_stops() {
    let mut h = with_waiting_words().await;
    h.stop().await.expect("a clean stop");
    assert_eq!(h.messenger.chat(), ["One. Two. ", "Three."]);
}

#[tokio::test(start_paused = true)]
async fn a_new_sign_in_sends_nothing_twice() {
    let h = with_waiting_words().await;
    h.messenger.sign_in_again();
    seconds(3).await;
    assert_eq!(h.messenger.edits().len(), 1, "the edit still waits");
    h.messenger.release_outcomes();
    seconds(1).await;
    assert_eq!(h.messenger.chat(), ["One. Two. Three."]);

    let h = in_a_turn().await;
    h.messenger.hold_outcomes();
    h.backend.text("One. ");
    seconds(1).await;
    h.messenger.sign_in_again();
    seconds(1).await;
    h.messenger.release_outcomes();
    assert_eq!(ended_held(&h).await, ["One. "]);
}

async fn ended_held(h: &Harness) -> Vec<String> {
    h.backend.turn_ended(false);
    h.idle().await;
    seconds(5).await;
    h.messenger.release_outcomes();
    h.messenger.chat()
}

#[tokio::test(start_paused = true)]
async fn what_a_refused_edit_had_follows_what_the_owner_wrote_meanwhile() {
    let h = in_a_turn().await;
    h.backend.text("One. ");
    seconds(3).await;
    h.messenger.hold_outcomes();
    h.messenger.refuse_next_edit();
    h.backend.text("Two. ");
    seconds(3).await;
    h.messenger.owner_says("wait");
    settle().await;
    h.backend.text("Three. ");
    seconds(1).await;
    h.messenger.release_outcomes();
    settle().await;
    h.messenger.release_outcomes();
    h.backend.text("Four.");
    let chat = ended_held(&h).await;
    assert_eq!(chat[..2], ["One. ", "> wait"]);
    let below = chat[2..].concat();
    for word in ["Two.", "Three.", "Four."] {
        assert_eq!(below.matches(word).count(), 1, "{word} in {chat:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn what_the_sdk_cannot_store_now_goes_out_later() {
    let h = in_a_turn().await;
    let full = || push_sdk::SdkError::Storage("the disk is full".into());
    h.messenger.fail_next("send_rich", full());
    h.backend.text("One. ");
    seconds(3).await;
    assert_eq!(h.messenger.chat(), ["One. "]);
    h.messenger.fail_next("edit_rich", full());
    h.backend.text("Two. ");
    seconds(3).await;
    assert_eq!(ended(&h).await, ["One. Two. "]);
}

fn task(h: &Harness) {
    h.backend.emit(BackendEvent::TaskCompleted {
        id: "t".into(),
        description: "Lint".into(),
        status: TaskStatus::Completed,
        background: true,
        report: None,
    });
}

fn says(h: &Harness, cursor: u64, text: &str, urgent: bool) {
    h.backend.emit(BackendEvent::AgentMessage {
        cursor,
        label: "Build".into(),
        text: text.into(),
        urgent,
    });
}

#[tokio::test(start_paused = true)]
async fn what_happens_in_the_background_waits_for_the_end_of_the_text() {
    let h = in_a_turn().await;
    h.backend.text("It ");
    seconds(3).await;
    task(&h);
    says(&h, 1, "ready", false);
    settle().await;
    h.backend.text("runs now.");
    seconds(3).await;
    assert_eq!(h.messenger.chat(), ["It runs now."]);
    h.backend.emit(BackendEvent::TextEnded);
    h.backend.text("And more.");
    assert_eq!(
        ended(&h).await,
        ["It runs now.", "Task Lint completed.", "ready", "And more."]
    );
    assert_eq!(h.state.get().agent_message_cursor, Some(1));
}

#[tokio::test(start_paused = true)]
async fn the_background_waits_through_a_message_of_the_owner_and_comes_before_a_card() {
    let h = in_a_turn().await;
    h.backend.text("It ");
    seconds(3).await;
    task(&h);
    h.messenger.owner_says("wait");
    settle().await;
    h.backend.text("runs.");
    seconds(3).await;
    let _answer = h.backend.request(permission());
    h.card(1).await;
    assert_eq!(
        h.messenger.chat(),
        [
            "It ",
            "> wait",
            "runs.",
            "Task Lint completed.",
            "card agent.approval@1"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_urgent_message_and_the_end_of_a_turn_do_not_wait() {
    let h = in_a_turn().await;
    h.backend.text("It ");
    seconds(3).await;
    says(&h, 1, "fire", true);
    settle().await;
    assert_eq!(h.messenger.chat(), ["It ", "fire"]);
    h.backend.text("runs.");
    task(&h);
    assert_eq!(
        ended(&h).await,
        ["It ", "fire", "runs.", "Task Lint completed."]
    );
}

/// At the write limit a message of the agent reaches the server after one of the owner that the
/// bridge has already.
#[tokio::test(start_paused = true)]
async fn a_text_that_gets_its_place_below_the_owner_s_message_stays_whole() {
    let h = in_a_turn().await;
    let chat = h.messenger.conversation();
    let owner = h.messenger.owner_id();
    let early = h
        .messenger
        .message(chat, owner, push_sdk::MessageKind::Text, "meanwhile");
    h.messenger.hold_outcomes();
    h.backend.text("Text 51 before the ");
    settle().await;
    h.messenger.inject(Event::MessageAdded(early));
    settle().await;
    h.backend.text("call.");
    h.backend.emit(BackendEvent::TextEnded);
    seconds(3).await;
    h.messenger.release_outcomes();
    let chat = ended_held(&h).await;
    assert_eq!(chat, ["Text 51 before the call.", "> meanwhile"]);
}

#[tokio::test(start_paused = true)]
async fn an_error_of_the_model_and_a_task_are_said_in_few_words() {
    let h = Harness::started().await;
    h.backend.next_prompt(Err(crate::backend::BackendError {
        method: "session/prompt".into(),
        code: "turn".into(),
        message: "LLM error: overloaded".into(),
        kind: crate::backend::ErrorKind::Refused,
    }));
    h.messenger.owner_says("go");
    h.reply_containing("LLM error").await;
    h.backend.emit(BackendEvent::TaskCompleted {
        id: "t".into(),
        description: format!("You are a reviewer.\n{}", "Read on. ".repeat(40)),
        status: TaskStatus::Completed,
        background: true,
        report: None,
    });
    h.reply_containing("completed").await;
    let replies = h.replies();
    assert_eq!(replies[0], "LLM error: overloaded");
    assert!(replies[1].starts_with("Task You are a reviewer. Read on."));
    assert!(!replies[1].contains('\n') && replies[1].chars().count() < 100);
}
