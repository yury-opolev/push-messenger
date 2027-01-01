//! What the chat missed while the session was not connected, as one message: each message can
//! ring the owner's phone, and this may ring it once at most.

use std::time::Duration;

use serde_json::{Value, json};

use super::{AttachBackend, CALL_TIMEOUT, optional_text, text};
use crate::backend::ErrorKind;
use crate::mask;
use crate::render::TEXT_PAGE;

/// The most entries for a session that was connected before, and for a new one.
const MISSED: u64 = 50;
const FIRST: u64 = 10;

const ENTRY_CHARS: usize = 800;
/// One page, with room for the first and the last line.
const ALL_CHARS: usize = TEXT_PAGE - 300;

/// What `session/getHistory` answered, for the chat.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Missed {
    /// `None`: the chat missed nothing.
    pub message: Option<String>,
    /// The id of the newest entry.
    pub newest: Option<String>,
}

pub(super) fn missed(result: &Value, is_first: bool) -> Missed {
    let entries = result.get("entries").and_then(Value::as_array);
    let entries = entries.map(Vec::as_slice).unwrap_or_default();
    let mut shown = Vec::new();
    let mut left_out = result.get("omitted").and_then(Value::as_u64).unwrap_or(0);
    let mut room = ALL_CHARS;
    for line in entries.iter().rev().filter_map(line) {
        let length = line.chars().count() + 2;
        if left_out_here(&shown, room, length) {
            left_out += 1;
            room = 0;
        } else {
            room -= length;
            shown.push(line);
        }
    }
    shown.reverse();
    if left_out > 0 {
        let entries = if left_out == 1 {
            "entry is"
        } else {
            "entries are"
        };
        shown.push(format!(
            "{left_out} earlier {entries} only in the terminal."
        ));
    }
    let title = if is_first {
        "The session so far:"
    } else {
        "While this chat was offline:"
    };
    Missed {
        message: (!shown.is_empty()).then(|| format!("{title}\n\n{}", shown.join("\n\n"))),
        newest: entries.last().and_then(|entry| optional_text(entry, "id")),
    }
}

/// Nothing older follows an entry that did not fit, so the message has no holes.
fn left_out_here(shown: &[String], room: usize, length: usize) -> bool {
    length > room && !shown.is_empty()
}

/// One entry; `None` for what the chat has already or cannot show.
fn line(entry: &Value) -> Option<String> {
    let words = text(entry, "text");
    let words = mask::cap(words.trim(), ENTRY_CHARS);
    if words.is_empty() {
        return None;
    }
    let by_user = text(entry, "role") == "user";
    let by_agent = text(entry, "role") == "assistant";
    match text(entry, "origin").as_str() {
        "remote" | "agent" if by_user => None,
        "schedule" if by_user => Some(format!("From a schedule: {words}")),
        _ if by_user => Some(format!("From the terminal: {words}")),
        _ if by_agent => Some(format!("Coda: {words}")),
        _ => Some(words),
    }
}

pub(super) const HISTORY_TRIES: usize = 3;
const HISTORY_PAUSE: Duration = Duration::from_secs(2);

impl AttachBackend {
    /// Asks the program for what came after `last`.
    pub(super) async fn history(&self, last: Option<&str>) -> Option<Value> {
        let limit = if last.is_some() { MISSED } else { FIRST };
        let params = json!({ "afterId": last, "limit": limit });
        for _ in 0..HISTORY_TRIES {
            let wait = Some(CALL_TIMEOUT);
            let call = self
                .session
                .call("session/getHistory", params.clone(), wait);
            match call.await {
                Ok(result) => return Some(result),
                Err(error) => {
                    tracing::warn!(event = "history_failed", code = error.code.as_str());
                    if error.kind == ErrorKind::Unsupported || !self.session.is_running() {
                        return None;
                    }
                }
            }
            tokio::time::sleep(HISTORY_PAUSE).await;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(id: usize, role: &str, origin: &str, text: &str) -> Value {
        json!({ "id": format!("e{id}"), "role": role, "origin": origin, "text": text })
    }

    #[test]
    fn it_names_who_said_what_and_leaves_out_what_the_chat_has() {
        let result = json!({ "entries": [
            entry(1, "user", "terminal", "fix the cart"),
            entry(2, "assistant", "", "Fixed."),
            entry(3, "user", "remote", "from my phone"),
            entry(4, "user", "schedule", "nightly"),
            entry(5, "note", "", "Model: big."),
            entry(6, "assistant", "", "  "),
        ] });
        let missed = missed(&result, false);
        assert_eq!(missed.newest.as_deref(), Some("e6"));
        assert_eq!(
            missed.message.unwrap(),
            "While this chat was offline:\n\nFrom the terminal: fix the cart\n\nCoda: Fixed.\n\n\
             From a schedule: nightly\n\nModel: big."
        );
    }

    #[test]
    fn it_is_one_page_with_the_newest_and_counts_the_rest() {
        let entries: Vec<_> = (1..=50)
            .map(|id| entry(id, "assistant", "", &format!("{id}:{}", "x".repeat(2_000))))
            .collect();
        let missed = missed(&json!({ "entries": entries, "omitted": 7 }), false);
        let message = missed.message.unwrap();
        assert!(message.chars().count() <= TEXT_PAGE);
        assert!(message.contains("Coda: 50:") && message.contains("Coda: 47:"));
        assert!(!message.contains("Coda: 46:"));
        assert!(message.ends_with("53 earlier entries are only in the terminal."));
    }

    #[test]
    fn nothing_missed_is_no_message() {
        assert_eq!(missed(&json!({ "entries": [] }), false), Missed::default());
        let own = json!({ "entries": [entry(1, "user", "remote", "hi")] });
        let own = missed(&own, false);
        assert_eq!((own.message, own.newest.as_deref()), (None, Some("e1")));
        let first = json!({ "entries": [entry(1, "user", "terminal", "hi")], "omitted": 1 });
        assert_eq!(
            missed(&first, true).message.unwrap(),
            "The session so far:\n\nFrom the terminal: hi\n\n1 earlier entry is only in the terminal."
        );
    }
}
