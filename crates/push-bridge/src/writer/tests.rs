//! The sequence of messages, without a chat.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use super::*;
use crate::messenger::{param, template};

/// A chat that takes everything, or nothing.
#[derive(Default)]
struct Chat {
    /// Each message with its last text.
    lines: RefCell<Vec<(ClientMsgId, String)>>,
    bodies: RefCell<Vec<String>>,
    is_passed: Cell<bool>,
    fails: Cell<Option<Outcome>>,
    refuses_edits: Cell<bool>,
    last_edit: Cell<Option<ClientMsgId>>,
    edits: Cell<usize>,
}

impl Chat {
    fn texts(&self) -> Vec<String> {
        let lines = self.lines.borrow();
        lines.iter().map(|(_, text)| text.clone()).collect()
    }

    fn last(&self) -> ClientMsgId {
        self.lines.borrow().last().expect("a message").0
    }
}

impl Outlet for Chat {
    fn place(&self, id: ClientMsgId) -> Place {
        match !self.is_passed.get() && self.last() == id {
            true => Place::Newest,
            false => Place::Passed,
        }
    }

    fn send(&self, body: &str) -> Outcome {
        if let Some(failure) = self.fails.get() {
            return failure;
        }
        let (id, text) = (ClientMsgId::new(), param(body, "text").expect("a text"));
        self.lines.borrow_mut().push((id, text));
        self.bodies.borrow_mut().push(body.to_owned());
        self.is_passed.set(false);
        Outcome::Taken(id)
    }

    fn edit(&self, id: ClientMsgId, body: &str) -> Outcome {
        if self.refuses_edits.get() {
            return Outcome::Never;
        }
        if let Some(failure) = self.fails.get() {
            return failure;
        }
        assert!(
            self.place(id) == Place::Newest,
            "only the newest message changes"
        );
        let last = self.lines.borrow().len() - 1;
        self.lines.borrow_mut()[last].1 = param(body, "text").expect("a text");
        let edit = ClientMsgId::new();
        self.last_edit.set(Some(edit));
        self.edits.set(self.edits.get() + 1);
        Outcome::Taken(edit)
    }
}

fn moment(now: Instant) -> Moment {
    Moment {
        now,
        is_connected: true,
        is_near_limit: false,
        is_last_call: false,
    }
}

fn step(label: &str) -> Step {
    Step {
        label: label.to_owned(),
        failed: false,
        took: Some(Duration::from_millis(1_250)),
    }
}

/// A writer whose first message shows `text` and is stored, a while ago.
fn with_text(chat: &Chat, text: &str) -> (Writer, Instant) {
    let now = Instant::now();
    let mut writer = Writer::new(TextFormat::Plain);
    writer.text(text, now);
    writer.write(chat, moment(now + EDIT_INTERVAL));
    writer.is_sent(chat.last());
    (writer, now + 2 * EDIT_INTERVAL)
}

#[test]
fn one_edit_at_a_time_is_on_its_way() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    writer.text(" Two.", now);
    writer.write(&chat, moment(now + EDIT_INTERVAL));
    writer.text(" Three.", now);
    writer.write(&chat, moment(now + 3 * EDIT_INTERVAL));
    assert_eq!(
        (chat.texts(), chat.edits.get()),
        (vec!["One. Two.".to_owned()], 1)
    );
    writer.is_edited(chat.last());
    writer.write(&chat, moment(now + 3 * EDIT_INTERVAL));
    assert_eq!(chat.texts(), ["One. Two. Three."]);
}

#[test]
fn nothing_is_edited_without_a_connection_and_what_follows_goes_below() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    writer.text(" Two.", now);
    writer.end_text();
    let offline = Moment {
        is_connected: false,
        ..moment(now + EDIT_INTERVAL)
    };
    writer.write(&chat, offline);
    assert_eq!(chat.texts(), ["One."]);
    writer.write(
        &chat,
        Moment {
            is_last_call: true,
            ..offline
        },
    );
    assert_eq!(chat.texts(), ["One.", "Two."]);
}

#[test]
fn a_last_call_takes_no_second_edit() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    for part in [" Two.", " Three."] {
        writer.text(part, now);
        let last_call = Moment {
            is_last_call: true,
            ..moment(now + EDIT_INTERVAL)
        };
        writer.write(&chat, last_call);
    }
    assert_eq!(chat.texts(), ["One. Two.", "Three."]);
}

#[test]
fn near_the_limit_only_the_last_edit_of_a_message_goes_out() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    let busy = Moment {
        is_near_limit: true,
        ..moment(now + EDIT_INTERVAL)
    };
    writer.text(" Two.", now);
    writer.write(&chat, busy);
    assert_eq!(chat.edits.get(), 0);
    writer.end_text();
    writer.write(&chat, busy);
    writer.step(step("a"));
    writer.write(&chat, busy);
    assert_eq!(chat.texts(), ["One. Two."], "the edit is not stored yet");
    writer.is_edited(chat.last());
    writer.write(&chat, busy);
    assert_eq!(chat.texts(), ["One. Two.", "1 step"]);
}

#[test]
fn what_a_refused_edit_had_comes_in_a_new_message() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    writer.text(" Two.", now);
    writer.end_text();
    writer.write(&chat, moment(now));
    writer.is_refused(chat.last_edit.get().expect("an edit"));
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts(), ["One. Two.", "Two."]);
    writer.is_refused(chat.last());
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts().len(), 2, "a refused message is not repeated");
}

#[test]
fn a_message_that_cannot_be_sent_or_changed_stops_nothing() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    chat.fails.set(Some(Outcome::Never));
    writer.text(" Two.", now);
    writer.end_text();
    writer.write(&chat, moment(now));
    chat.fails.set(None);
    writer.step(step("a"));
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts(), ["One.", "1 step"]);
}

#[test]
fn a_message_that_cannot_be_stored_now_goes_out_with_the_next_update() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    for part in [" Two.", " Three."] {
        writer.text(part, now);
        writer.close();
        chat.fails.set(Some(Outcome::Later));
        writer.write(&chat, moment(now));
        chat.fails.set(None);
        writer.write(&chat, moment(now));
        writer.is_edited(chat.last());
    }
    assert_eq!(chat.texts(), ["One. Two.", " Three."]);
}

#[test]
fn a_refused_edit_of_a_message_that_is_left_comes_below() {
    let chat = Chat::default();
    let (mut writer, now) = with_text(&chat, "One.");
    writer.text(" Two.", now);
    writer.write(&chat, moment(now + EDIT_INTERVAL));
    let edit = chat.last_edit.get().expect("an edit");
    chat.is_passed.set(true);
    writer.text(" Three.", now);
    writer.finish(now);
    writer.write(&chat, moment(now + EDIT_INTERVAL));
    writer.is_refused(edit);
    writer.write(&chat, moment(now + EDIT_INTERVAL));
    assert_eq!(chat.texts(), ["One. Two.", "Three.", "Two."]);
}

#[test]
fn thinking_goes_out_with_what_follows_it() {
    let chat = Chat::default();
    let now = Instant::now();
    let mut writer = Writer::new(TextFormat::Markdown);
    let thinking = |at: usize| param(&chat.bodies.borrow()[at], "thinking");
    writer.thinking(" \n");
    writer.thinking("Plan A");
    writer.step(step("a"));
    writer.thinking("Plan");
    writer.thinking(" B");
    writer.text("Done.", now);
    writer.thinking(&format!("{}THE END", "a b ".repeat(9_000)));
    writer.finish(now);
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts(), ["1 step", "Done.", ONLY_THINKING]);
    assert_eq!(thinking(0).as_deref(), Some("Plan A"));
    assert_eq!(thinking(1).as_deref(), Some("Plan B"));
    let last = thinking(2).expect("the last thinking");
    assert!(last.ends_with("THE END") && last.chars().count() == THINKING_TAIL);
    assert_eq!(template(&chat.bodies.borrow()[1]), "agent.reply@2");
}

#[test]
fn a_step_that_ends_inside_a_text_follows_it() {
    let chat = Chat::default();
    let now = Instant::now();
    let mut writer = Writer::new(TextFormat::Plain);
    writer.text("One ", now);
    writer.step(step("a"));
    writer.text("two.", now);
    writer.text("", now);
    writer.end_text();
    writer.text("\n \n", now);
    writer.step(step("b"));
    writer.text("\n\nThree.", now);
    writer.close();
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts(), ["One two.", "2 steps", "Three."]);
}

#[test]
fn many_steps_and_long_texts_take_several_messages() {
    let chat = Chat::default();
    let now = Instant::now();
    let mut writer = Writer::new(TextFormat::Plain);
    for _ in 0..120 {
        writer.step(step("a"));
    }
    let text: String = (0..1_500).map(|i| format!("w{i} ")).collect();
    writer.text(&text, now);
    writer.finish(now);
    writer.write(&chat, moment(now));
    let texts = chat.texts();
    assert_eq!(texts[..3], ["50 steps", "50 steps", "20 steps"]);
    assert_eq!(texts[3..].concat(), text);
    let body: serde_json::Value = serde_json::from_str(&chat.bodies.borrow()[0]).unwrap();
    assert_eq!(body["params"]["steps"][0]["detail"], "1.2 s");
}

#[test]
fn a_growing_text_changes_its_full_page_once_more() {
    let chat = Chat::default();
    let text: String = (0..900).map(|i| format!("w{i} ")).collect();
    let (mut writer, now) = with_text(&chat, &text[..3_990]);
    writer.text(&text[3_990..], now);
    writer.finish(now);
    writer.write(&chat, moment(now));
    writer.is_edited(chat.last());
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts().len(), 2);
    assert!(chat.texts().concat() == text, "{:?}", chat.texts());
}

#[test]
fn a_step_names_its_task_and_hides_secrets() {
    assert_eq!(
        step_of("grep", "TODO", Some("Find the callers")),
        "Find the callers: grep TODO"
    );
    let long = step_of("view", &"ab ".repeat(70), Some("Review"));
    assert!(long.starts_with("Review: view ab") && long.chars().count() == 80);
    assert!(!step_of("bash", "curl -H 'authorization: bearer t0k3n'", None).contains("t0k3n"));
}

#[test]
fn near_the_limit_a_text_waits_a_while_before_it_shows_its_first_part() {
    let chat = Chat::default();
    let now = Instant::now();
    let mut writer = Writer::new(TextFormat::Plain);
    writer.text("One two", now);
    let busy = |now| Moment {
        is_near_limit: true,
        ..moment(now)
    };
    writer.write(&chat, busy(now));
    assert_eq!(chat.texts(), Vec::<String>::new());
    writer.write(&chat, busy(now + 2 * EDIT_INTERVAL));
    assert_eq!(chat.texts(), ["One two"]);
}

/// A message with more than a page follows, whose break lies before what the message shows.
fn with_a_page_to_break(chat: &Chat) -> (Writer, Instant, String) {
    let text = format!("{}\n{}", "a b ".repeat(962), ".".repeat(300));
    let shown = text[..3_949].to_owned() + " ";
    let (mut writer, now) = with_text(chat, &shown);
    let rest = "d e ".repeat(200);
    writer.text(&rest, now);
    writer.finish(now);
    (writer, now, shown + &rest)
}

#[test]
fn a_page_break_above_what_is_shown_survives_an_edit_that_fails() {
    let chat = Chat::default();
    let (mut writer, now, text) = with_a_page_to_break(&chat);
    chat.refuses_edits.set(true);
    writer.write(&chat, moment(now));
    assert!(chat.texts().concat() == text, "{:?}", chat.texts());
}

#[test]
fn a_page_break_above_what_is_shown_survives_a_refused_edit() {
    let chat = Chat::default();
    let (mut writer, now, text) = with_a_page_to_break(&chat);
    let before = chat.texts();
    writer.write(&chat, moment(now));
    assert!(
        chat.texts()[0].len() < before[0].len(),
        "the page is shorter"
    );
    chat.lines.borrow_mut()[0].1.clone_from(&before[0]);
    writer.is_refused(chat.last_edit.get().expect("an edit"));
    writer.write(&chat, moment(now));
    assert!(chat.texts().concat() == text, "{:?}", chat.texts());
}

/// The first edit is refused after its message was left, and its text cannot be stored yet. So the
/// message with the second edit is not the first one any more.
fn with_two_edits(chat: &Chat) -> (Writer, Instant, ClientMsgId) {
    let (mut writer, now) = with_text(chat, "One.");
    writer.text(" Two.", now);
    writer.write(chat, moment(now + EDIT_INTERVAL));
    let first = chat.last_edit.get().expect("an edit");
    chat.is_passed.set(true);
    writer.text(" Three.", now);
    writer.write(chat, moment(now + EDIT_INTERVAL));
    writer.is_sent(chat.last());
    writer.text(" Four.", now);
    writer.write(chat, moment(now + 3 * EDIT_INTERVAL));
    let second = chat.last_edit.get().expect("an edit");
    assert_eq!(chat.texts(), ["One. Two.", "Three. Four."]);
    chat.fails.set(Some(Outcome::Later));
    writer.is_refused(first);
    writer.write(chat, moment(now + 3 * EDIT_INTERVAL));
    (writer, now + 4 * EDIT_INTERVAL, second)
}

#[test]
fn two_refused_edits_lose_nothing_while_nothing_can_be_stored() {
    let chat = Chat::default();
    let (mut writer, now, second) = with_two_edits(&chat);
    writer.is_refused(second);
    writer.write(&chat, moment(now));
    chat.fails.set(None);
    writer.finish(now);
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts()[2..], ["Two.", "Four."]);
}

#[test]
fn an_edit_is_confirmed_also_behind_a_message_that_waits() {
    let chat = Chat::default();
    let (mut writer, now, _) = with_two_edits(&chat);
    writer.is_edited(chat.last());
    chat.fails.set(None);
    writer.text(" Five.", now);
    writer.finish(now);
    writer.write(&chat, moment(now));
    assert_eq!(chat.texts()[2..], ["Two.", "Five."]);
}
