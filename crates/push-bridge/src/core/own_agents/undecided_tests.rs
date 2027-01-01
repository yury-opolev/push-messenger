//! Texts of other sessions that the program did not decide on before the bridge ended.

use std::time::Duration;

use push_sdk::{
    ContactState, ConversationId, Event, InboundPolicy, Message, ScanState, SdkError, UserId,
};
use serde_json::{Value, json};

use super::session_texts::tests::{done, state, states};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::{attached_again, attached_again_as, attached_as};
use crate::core::tests::{Harness, settle};
use crate::messenger::{TestMessenger, server_error};

/// One session and the chat with another one.
struct Pair {
    h: Harness,
    terminal: Terminal,
    other: UserId,
    chat: ConversationId,
}

fn gate() -> Value {
    json!({ "gatesSessions": true })
}

impl Pair {
    async fn new() -> Self {
        Self::greeted(gate()).await
    }

    async fn greeted(more: Value) -> Self {
        let (h, terminal) = attached_as(more, |_| {}).await;
        let other = h.messenger.add_session("s-one", "Shop");
        let chat = h.messenger.conversation_with(other);
        Self {
            h,
            terminal,
            other,
            chat,
        }
    }

    /// The bridge ends as after a kill, and starts again with the same state.
    async fn again(self) -> Self {
        self.again_as(gate()).await
    }

    async fn again_as(self, more: Value) -> Self {
        let (h, terminal) = attached_again(&self.h, more).await;
        let (other, chat) = (self.other, self.chat);
        Self {
            h,
            terminal,
            other,
            chat,
        }
    }

    /// The other session writes `text`, and the server keeps it.
    fn gets(&self, text: &str) -> Message {
        let message = self.h.messenger.says_stated(self.other, text, true);
        self.h.messenger.keep_in_history(message.clone());
        message
    }

    /// The program gets `text` as a prompt.
    async fn hears(&mut self, text: &str) -> Value {
        let prompt = self.terminal.hears().await;
        assert_eq!(prompt["method"], "session/prompt", "{prompt}");
        let heard = prompt["params"]["text"].as_str().unwrap();
        assert!(heard.contains(text), "{heard} instead of {text}");
        prompt
    }

    async fn says(&mut self, prompt: &Value, state: &str) {
        let report = json!({ "promptId": prompt["params"]["promptId"], "state": state });
        self.terminal.tells("attach/promptState", report).await;
        settle().await;
    }

    /// The program gets `text`, and its owner has to decide.
    async fn waits(&mut self, text: &str) -> (Message, Value) {
        let message = self.gets(text);
        let prompt = self.hears(text).await;
        self.says(&prompt, "waiting").await;
        (message, prompt)
    }

    fn states(&self) -> Vec<(String, String)> {
        states(&self.h, self.chat)
    }

    /// How far the chat is marked as read.
    fn read_to(&self) -> Option<i64> {
        let reads = self.h.messenger.reads();
        let here = reads.iter().rev().find(|(chat, _)| *chat == self.chat);
        here.map(|(_, seq)| *seq)
    }

    fn is_empty(&self) -> bool {
        self.h.state.get().unhandled.undecided.is_empty()
    }
}

/// The rule: only a last word ends it, and the sender hears that word about its first message.
#[tokio::test(start_paused = true)]
async fn a_text_that_waits_comes_again_after_a_new_start_until_it_is_decided() {
    for word in ["refused", "taken", "closed"] {
        let mut pair = Pair::new().await;
        let (message, first) = pair.waits("one").await;
        assert_eq!(pair.states(), [state("waiting", &message)]);
        let mut ids = vec![first["params"]["promptId"].clone()];
        for _ in 0..2 {
            pair = pair.again().await;
            let prompt = pair.hears("one").await;
            let id = prompt["params"]["promptId"].clone();
            assert!(!ids.contains(&id), "a new id each time");
            ids.push(id);
            pair.says(&prompt, "waiting").await;
            assert_eq!(pair.states(), [], "the sender knows that it waits");
            if ids.len() == 3 {
                assert!(pair.read_to().is_none_or(|seq| seq < message.seq.unwrap()));
                pair.says(&prompt, word).await;
                pair.says(&prompt, word).await;
            }
        }
        assert_eq!(pair.states(), [state(word, &message)]);
        assert_eq!(pair.read_to(), message.seq);

        let mut pair = pair.again().await;
        pair.terminal.hears_nothing().await;
        assert_eq!(pair.states(), []);
        assert!(pair.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_newer_text_that_was_taken_meanwhile_does_not_come_again() {
    let mut pair = Pair::new().await;
    let (first, _) = pair.waits("one").await;
    let second = pair.gets("two");
    let prompt = pair.hears("two").await;
    pair.says(&prompt, "taken").await;
    done(&mut pair.terminal, &prompt).await;
    assert!(pair.read_to().is_none_or(|seq| seq < first.seq.unwrap()));

    let mut pair = pair.again().await;
    let prompt = pair.hears("one").await;
    pair.terminal.hears_nothing().await;
    pair.says(&prompt, "refused").await;
    assert_eq!(pair.states(), [state("refused", &first)]);
    assert_eq!(pair.read_to(), first.seq, "the later one was read before");
    assert!(second.seq > first.seq);
}

#[tokio::test(start_paused = true)]
async fn waiting_texts_come_in_their_order_before_newer_ones() {
    let mut pair = Pair::new().await;
    pair.waits("one").await;
    pair.waits("two").await;
    let mut pair = pair.again().await;
    pair.gets("three");
    for text in ["one", "two", "three"] {
        let prompt = pair.hears(text).await;
        pair.terminal.hears_nothing().await;
        pair.says(&prompt, "waiting").await;
    }
}

/// The program ended before it said anything. So nobody saw the text.
#[tokio::test(start_paused = true)]
async fn a_text_without_a_word_comes_again_and_no_error_goes_out() {
    let mut pair = Pair::new().await;
    let message = pair.gets("one");
    pair.hears("one").await;
    // Another turn runs meanwhile. That one is not about this text.
    let turn = json!({ "turnId": "t1", "phase": "thinking" });
    pair.terminal.tells("event/activity", turn).await;
    settle().await;
    let Pair {
        mut h,
        terminal,
        other,
        chat,
    } = pair;
    drop(terminal);
    settle().await;
    h.stop().await.unwrap();
    assert_eq!(h.messenger.texts(), []);
    let said = format!("{:?}", h.messenger.sent_rich());
    assert!(!said.contains("session/prompt"), "{said}");

    let (h, terminal) = attached_again(&h, gate()).await;
    let mut pair = Pair {
        h,
        terminal,
        other,
        chat,
    };
    let prompt = pair.hears("one").await;
    pair.says(&prompt, "refused").await;
    assert_eq!(pair.states(), [state("refused", &message)]);
}

/// As before: the answer or the start of its turn says that such a program has the text.
#[tokio::test(start_paused = true)]
async fn a_program_that_says_no_states_gets_no_text_twice() {
    let mut pair = Pair::greeted(json!({})).await;
    pair.gets("one");
    let prompt = pair.hears("one").await;
    let turn = json!({ "turnId": "t1", "phase": "thinking" });
    pair.terminal.tells("event/activity", turn).await;
    settle().await;
    let mut pair = pair.again_as(json!({})).await;
    pair.terminal.hears_nothing().await;
    pair.gets("two");
    let next = pair.hears("two").await;
    done(&mut pair.terminal, &next).await;
    let mut pair = pair.again().await;
    pair.terminal.hears_nothing().await;
    assert!(prompt["params"]["promptId"].is_string());
}

/// The answer to the prompt is no last word while the text waits.
#[tokio::test(start_paused = true)]
async fn an_answered_prompt_that_waits_still_waits() {
    let mut pair = Pair::new().await;
    let (message, prompt) = pair.waits("one").await;
    done(&mut pair.terminal, &prompt).await;
    let mut pair = pair.again().await;
    let prompt = pair.hears("one").await;
    pair.says(&prompt, "taken").await;
    assert_eq!(pair.states(), [state("taken", &message)]);
}

/// The time while the session was away is no reason to lose the text.
#[tokio::test(start_paused = true)]
async fn an_old_text_and_an_edited_one_come_as_they_are_now() {
    let mut pair = Pair::new().await;
    let (message, _) = pair.waits("one").await;
    let edited = Message {
        body: Some("one, but better".into()),
        server_ts: Some(3_600_000_000),
        ..message
    };
    pair.h.messenger.change_in_history(edited);
    let mut pair = pair.again().await;
    pair.hears("one, but better").await;
}

#[tokio::test(start_paused = true)]
async fn a_text_that_was_deleted_meanwhile_is_forgotten() {
    for is_known in [true, false] {
        let mut pair = Pair::new().await;
        let message = if is_known {
            pair.waits("one").await.0
        } else {
            let message = pair.h.messenger.says_stated(pair.other, "one", true);
            let prompt = pair.hears("one").await;
            pair.says(&prompt, "waiting").await;
            message
        };
        if is_known {
            pair.h.messenger.change_in_history(Message {
                body: None,
                deleted: true,
                ..message
            });
        }
        let mut pair = pair.again().await;
        pair.terminal.hears_nothing().await;
        assert!(pair.is_empty());
        // It holds nothing up.
        let next = pair.gets("two");
        let prompt = pair.hears("two").await;
        pair.says(&prompt, "taken").await;
        assert_eq!(pair.read_to(), next.seq);
    }
}

#[tokio::test(start_paused = true)]
async fn a_text_of_a_sender_that_is_gone_reaches_nobody() {
    let mut pair = Pair::new().await;
    pair.waits("one").await;
    pair.h
        .messenger
        .set_contact(pair.other, ContactState::Blocked);
    let mut pair = pair.again().await;
    pair.terminal.hears_nothing().await;
    assert!(pair.is_empty());
}

/// The computer was disconnected while the text waited, so its text counts as another's now.
#[tokio::test(start_paused = true)]
async fn a_waiting_text_of_a_disconnected_computer_is_one_of_a_normal_agent() {
    for mode in ["default", "bypassPermissions"] {
        let mut pair = Pair::new().await;
        let (message, _) = pair.waits("one").await;
        pair.h.messenger.connect_computer(pair.other, None);
        let more = json!({ "gatesSessions": true, "permissionMode": mode });
        let mut pair = pair.again_as(more).await;
        if mode == "default" {
            let prompt = pair.hears("one").await;
            let sender = &prompt["params"]["sender"];
            assert_eq!(sender["isSession"], false);
            assert_eq!(sender["approvalsOff"], false);
            done(&mut pair.terminal, &prompt).await;
            assert_eq!(pair.states(), [state("taken", &message)]);
        } else {
            assert_eq!(pair.terminal.hears().await["method"], "attach/refused");
            settle().await;
            assert_eq!(pair.states(), [state("approvals_off", &message)]);
        }
        assert!(pair.is_empty());
    }
}

/// The program decided while the server was away, and the bridge ended before it came back.
#[tokio::test(start_paused = true)]
async fn a_last_word_that_the_server_did_not_get_is_sent_again_without_the_text() {
    let mut pair = Pair::new().await;
    let (message, prompt) = pair.waits("one").await;
    pair.h.messenger.hold_outcomes();
    pair.says(&prompt, "refused").await;
    let mut pair = pair.again().await;
    pair.terminal.hears_nothing().await;
    assert_eq!(pair.states(), [state("refused", &message)]);
    assert!(pair.is_empty());
}

/// The read of a text fails: it stays for the next start.
#[tokio::test(start_paused = true)]
async fn a_text_that_the_server_does_not_give_now_stays_noted() {
    let mut pair = Pair::new().await;
    pair.waits("one").await;
    let (h, mut terminal) = {
        pair.h.messenger.fail_history_of_next_device();
        attached_again(&pair.h, gate()).await
    };
    terminal.hears_nothing().await;
    pair = Pair {
        h,
        terminal,
        ..pair
    };
    let mut pair = pair.again().await;
    pair.hears("one").await;
}

/// So the file and the program stay small, whatever the other session sends.
#[tokio::test(start_paused = true)]
async fn only_so_many_texts_of_a_sender_wait_in_the_program() {
    let mut pair = Pair::new().await;
    let mut prompts = Vec::new();
    for index in 0..20 {
        prompts.push(pair.waits(&format!("text {index}.")).await.1);
    }
    pair.gets("one more");
    pair.terminal.hears_nothing().await;
    // They all come again, and the later one still waits behind them.
    let mut pair = pair.again().await;
    prompts.clear();
    for index in 0..20 {
        let prompt = pair.hears(&format!("text {index}.")).await;
        pair.says(&prompt, "waiting").await;
        prompts.push(prompt);
    }
    pair.terminal.hears_nothing().await;
    pair.says(&prompts[7], "refused").await;
    pair.hears("one more").await;
}

/// An edit of a text that the program has changes nothing, and a delete ends the wait.
#[tokio::test(start_paused = true)]
async fn a_text_deleted_while_it_waits_holds_nothing() {
    let mut pair = Pair::new().await;
    let (message, _) = pair.waits("one").await;
    let deleted = Message {
        body: None,
        deleted: true,
        ..message
    };
    pair.h.messenger.inject(Event::MessageDeleted(deleted));
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(pair.is_empty());
}

/// The program refused a text, and the server did not hear it. The next run cannot read who wrote
/// it: `fail` says why.
async fn with_an_unsent_word(fail: impl FnOnce(&TestMessenger)) -> (Pair, Message) {
    let mut pair = Pair::new().await;
    let (message, prompt) = pair.waits("one").await;
    pair.h.messenger.hold_outcomes();
    pair.says(&prompt, "refused").await;
    let (h, terminal) = attached_again_as(&pair.h, gate(), fail).await;
    let mut pair = Pair {
        h,
        terminal,
        ..pair
    };
    pair.terminal.hears_nothing().await;
    (pair, message)
}

/// No answer about the sender is not the answer that it is no session.
#[tokio::test(start_paused = true)]
async fn a_last_word_waits_for_the_next_start_when_its_sender_cannot_be_read() {
    let profile = |server: &TestMessenger| server.fail_next_profile(server_error("invalid"));
    let direct =
        |server: &TestMessenger| server.fail_next("existing_direct", server_error("invalid"));
    for (pair, message) in [
        with_an_unsent_word(profile).await,
        with_an_unsent_word(direct).await,
    ] {
        assert_eq!(pair.states(), []);
        assert!(!pair.is_empty());
        let mut pair = pair.again().await;
        pair.terminal.hears_nothing().await;
        assert_eq!(pair.states(), [state("refused", &message)]);
        assert!(pair.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_last_word_goes_out_in_the_same_run_once_the_server_is_back() {
    let away = |server: &TestMessenger| server.fail_next_profile(SdkError::Offline);
    let (pair, message) = with_an_unsent_word(away).await;
    assert_eq!(pair.states(), [state("refused", &message)]);
    assert!(pair.is_empty());
}

/// The server says that the sender is no session any more: nobody waits for the word.
#[tokio::test(start_paused = true)]
async fn a_last_word_to_a_sender_that_is_no_session_is_dropped() {
    let gone = |server: &TestMessenger| server.make_no_session("s-one");
    let (pair, _) = with_an_unsent_word(gone).await;
    assert_eq!(pair.states(), []);
    assert!(pair.is_empty());
}

/// The text counts as one of a normal agent now, so the bridge answers it itself.
#[tokio::test(start_paused = true)]
async fn a_waiting_command_that_the_bridge_answers_gets_a_last_word() {
    let mut pair = Pair::new().await;
    let (message, _) = pair.waits("/help").await;
    pair.h.messenger.connect_computer(pair.other, None);
    let mut pair = pair.again().await;
    pair.terminal.hears_nothing().await;
    assert_eq!(pair.states(), [state("taken", &message)]);
    assert!(pair.is_empty());
}

/// No answer about the sender says nothing about the text: it stays for the next start.
#[tokio::test(start_paused = true)]
async fn a_waiting_text_stays_noted_when_its_sender_cannot_be_read() {
    for mode in ["default", "bypassPermissions"] {
        let mut pair = Pair::new().await;
        let (message, _) = pair.waits("one").await;
        let more = json!({ "gatesSessions": true, "permissionMode": mode });
        let fail = |server: &TestMessenger| server.fail_next_profile(server_error("invalid"));
        let (h, terminal) = attached_again_as(&pair.h, more, fail).await;
        pair = Pair {
            h,
            terminal,
            ..pair
        };
        pair.terminal.hears_nothing().await;
        assert_eq!(pair.states(), [], "{mode}");
        assert_eq!(pair.h.messenger.texts(), [], "{mode}");
        assert!(!pair.is_empty(), "{mode}");
        assert!(pair.read_to().is_none_or(|seq| seq < message.seq.unwrap()));

        let mut pair = pair.again().await;
        let prompt = pair.hears("one").await;
        pair.says(&prompt, "taken").await;
        assert_eq!(pair.states(), [state("taken", &message)]);
        assert_eq!(pair.read_to(), message.seq);
        assert!(pair.is_empty());
    }
}

/// The text that stays does not hold up the ones that come after it.
#[tokio::test(start_paused = true)]
async fn a_new_text_goes_on_while_an_older_one_stays_noted() {
    let mut pair = Pair::new().await;
    let (first, _) = pair.waits("one").await;
    let fail = |server: &TestMessenger| server.fail_next_profile(server_error("invalid"));
    let (h, terminal) = attached_again_as(&pair.h, gate(), fail).await;
    pair = Pair {
        h,
        terminal,
        ..pair
    };
    pair.terminal.hears_nothing().await;
    tokio::time::sleep(Duration::from_secs(61)).await;
    pair.gets("two");
    let prompt = pair.hears("two").await;
    pair.says(&prompt, "taken").await;
    assert!(pair.read_to().is_none_or(|seq| seq < first.seq.unwrap()));

    let mut pair = pair.again().await;
    pair.hears("one").await;
    pair.terminal.hears_nothing().await;
}

/// A text with a file waits for the owner. The bridge starts again in `mode`, and the file takes
/// three seconds to arrive. Then `change` sets up what the server says about the sender.
async fn with_a_slow_file(mode: &str, change: impl FnOnce(&Pair)) -> (Pair, Message) {
    let (h, terminal) = attached_as(gate(), |server| {
        server.set_files_policy(InboundPolicy::OwnerAgents);
    })
    .await;
    let other = h.messenger.add_session("s-one", "Shop");
    let chat = h.messenger.conversation_with(other);
    let mut pair = Pair {
        h,
        terminal,
        other,
        chat,
    };
    let file = [("notes.txt", &b"plan"[..], ScanState::Clean)];
    let message = Message {
        approvals_off: Some(true),
        ..pair.h.messenger.sends_files(other, "read this", &file)
    };
    pair.h.messenger.keep_in_history(message.clone());
    let prompt = pair.hears("read this").await;
    pair.says(&prompt, "waiting").await;

    let more = json!({ "gatesSessions": true, "permissionMode": mode });
    let mut release = None;
    let hold = |server: &TestMessenger| release = Some(server.hold_next_download());
    let (h, terminal) = attached_again_as(&pair.h, more, hold).await;
    pair = Pair {
        h,
        terminal,
        ..pair
    };
    tokio::time::sleep(Duration::from_secs(3)).await;
    change(&pair);
    drop(release);
    (pair, message)
}

/// The sender is read again after the file came. No answer then says nothing about the text.
#[tokio::test(start_paused = true)]
async fn a_waiting_text_with_a_file_stays_noted_when_its_sender_cannot_be_read_again() {
    for mode in ["default", "bypassPermissions"] {
        for is_slow in [false, true] {
            let (mut pair, message) = with_a_slow_file(mode, |pair| {
                if is_slow {
                    pair.h.messenger.delay_answers(Duration::from_secs(3));
                } else {
                    let error = server_error("invalid");
                    pair.h.messenger.fail_next_profile(error);
                }
            })
            .await;
            pair.terminal.hears_nothing().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            pair.terminal.hears_nothing().await;
            assert_eq!(pair.states(), [], "{mode} {is_slow}");
            assert_eq!(pair.h.messenger.texts(), [], "{mode} {is_slow}");
            assert!(!pair.is_empty(), "{mode} {is_slow}");
            assert!(pair.read_to().is_none_or(|seq| seq < message.seq.unwrap()));

            let mut pair = pair.again().await;
            let prompt = pair.hears("read this").await;
            assert_eq!(prompt["params"]["sender"]["isSession"], true);
            pair.says(&prompt, "refused").await;
            assert_eq!(pair.states(), [state("refused", &message)]);
            assert_eq!(pair.read_to(), message.seq);
            assert!(pair.is_empty());
        }
    }
}

/// An answer that the computer is not connected is one.
#[tokio::test(start_paused = true)]
async fn a_waiting_text_with_a_file_of_a_disconnected_computer_is_decided() {
    let gone = |pair: &Pair| pair.h.messenger.connect_computer(pair.other, None);
    let (mut pair, message) = with_a_slow_file("bypassPermissions", gone).await;
    assert_eq!(pair.terminal.hears().await["method"], "attach/refused");
    settle().await;
    assert_eq!(pair.states(), [state("approvals_off", &message)]);
    assert!(pair.is_empty());
}

/// Each answer about the sender comes too late to say what is true now.
#[tokio::test(start_paused = true)]
async fn a_waiting_text_stays_noted_when_the_answers_about_its_sender_are_too_slow() {
    for mode in ["default", "bypassPermissions"] {
        let mut pair = Pair::new().await;
        let (message, _) = pair.waits("one").await;
        let more = json!({ "gatesSessions": true, "permissionMode": mode });
        let slow = |server: &TestMessenger| server.delay_answers(Duration::from_secs(3));
        let (h, terminal) = attached_again_as(&pair.h, more, slow).await;
        pair = Pair {
            h,
            terminal,
            ..pair
        };
        tokio::time::sleep(Duration::from_secs(60)).await;
        pair.terminal.hears_nothing().await;
        assert_eq!(pair.states(), [], "{mode}");
        assert!(!pair.is_empty(), "{mode}");

        let mut pair = pair.again().await;
        let prompt = pair.hears("one").await;
        pair.says(&prompt, "taken").await;
        assert_eq!(pair.states(), [state("taken", &message)]);
        assert!(pair.is_empty());
    }
}
