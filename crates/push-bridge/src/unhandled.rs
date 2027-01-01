//! What the bridge remembers across restarts about texts that did not reach the backend.
//! It holds ids, counts and positions, never a text.

use std::collections::BTreeMap;

use crate::backend::Delivery;
use crate::messenger::Range;
use push_sdk::ConversationId;
use serde::{Deserialize, Serialize};

/// The part of `state.json` about texts that were not handled. The keys are ids as text.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unhandled {
    /// The chats with texts that wait, each with the `seq` of the first and of the last
    /// one: a next run takes them up.
    pub waiting: BTreeMap<String, Range>,
    /// How many texts of each sender were lost since the owner was told.
    pub lost: BTreeMap<String, usize>,
    /// When the owner was told last (Unix ms).
    pub told_at_ms: Option<i64>,
    /// The chats with a text that nobody will handle, each with the `seq` of the first:
    /// no read position passes it.
    pub held: BTreeMap<String, i64>,
    /// The chats with a text the backend was given and has not taken, each with its `seq`.
    pub handed: BTreeMap<String, i64>,
    /// The texts of other sessions that the program got and did not decide on, by chat and
    /// `seq`: the next run gives them again.
    pub undecided: BTreeMap<String, BTreeMap<i64, Undecided>>,
    /// Attached sessions: what came of each chat. `None` before the first look.
    pub seen: Option<BTreeMap<String, ChatRecord>>,
    /// Attached sessions: the program closed, and the run that wrote this ended with it. Without
    /// that the program may go on with what it had.
    pub is_program_closed: bool,
    /// The cards that are open on the server: the next run closes them.
    pub cards: BTreeMap<String, NotedCard>,
    /// The owner's texts that wait: the next run says so if this one stops first.
    pub owner: Option<OwnerTexts>,
}

/// How far an attached session got in a chat, and what became of the texts that are not finished.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WrittenRecord")]
pub struct ChatRecord {
    /// The `seq` up to which the bridge has each entry.
    pub last: i64,
    /// By `seq`. After `last` only while the bridge could not read all before them.
    pub texts: BTreeMap<i64, Stage>,
}

/// A [`ChatRecord`] as a file has it. Test builds before 0.1.21 wrote a list of the `open` texts
/// instead. Nobody knows whether those ran.
#[derive(Default, Deserialize)]
#[serde(default)]
struct WrittenRecord {
    last: i64,
    texts: BTreeMap<i64, Stage>,
    open: Vec<i64>,
}

impl From<WrittenRecord> for ChatRecord {
    fn from(written: WrittenRecord) -> Self {
        let mut texts = written.texts;
        for seq in written.open {
            texts.entry(seq).or_insert(Stage::Handed);
        }
        Self {
            last: written.last,
            texts,
        }
    }
}

/// How far a text came.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The program does not have it. The next run gives it again.
    Known,
    /// The program has it. Nobody knows whether its turn began.
    Handed,
    /// Its turn began, so it never runs again by itself.
    Begun,
    /// Nothing is left to do. Only noted after [`ChatRecord::last`].
    Done,
}

/// A card that is open on the server.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WrittenCard")]
pub struct NotedCard {
    pub seq: i64,
    /// The bridge's own words that close it, while the server may not have them.
    pub said: Option<String>,
}

/// A [`NotedCard`] as a file has it. Test builds before 0.1.21 wrote only its `seq`.
#[derive(Deserialize)]
#[serde(untagged)]
enum WrittenCard {
    Seq(i64),
    Card { seq: i64, said: Option<String> },
}

impl From<WrittenCard> for NotedCard {
    fn from(written: WrittenCard) -> Self {
        match written {
            WrittenCard::Seq(seq) => Self { seq, said: None },
            WrittenCard::Card { seq, said } => Self { seq, said },
        }
    }
}

impl Unhandled {
    /// The text `seq` of `chat` is among [`Self::undecided`].
    pub fn is_undecided(&self, chat: ConversationId, seq: i64) -> bool {
        let texts = self.undecided.get(&chat.to_string());
        texts.is_some_and(|texts| texts.contains_key(&seq))
    }
}

/// A text of another session that waits for a decision, or whose sender waits for the word on it.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Undecided {
    /// Its sender heard that it waits.
    pub is_told: bool,
    /// The last word on it, while the server may not have the card with it.
    pub decided: Option<Delivery>,
}

/// The owner's texts that wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerTexts {
    pub first: i64,
    pub last: i64,
    pub count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test build before 0.1.21 wrote these. A bridge must start with them too.
    #[test]
    fn the_first_forms_of_cards_and_records_are_read() {
        let first = r#"{
            "seen": { "c-1": { "last": 7, "open": [3, 5] }, "c-2": { "last": 2 } },
            "cards": { "m-1": 12, "m-2": { "seq": 13, "said": "Done." } }
        }"#;
        let read: Unhandled = serde_json::from_str(first).expect("an old file");
        let seen = read.seen.as_ref().expect("the records");
        // Nobody knows whether those ran.
        let open = [(3, Stage::Handed), (5, Stage::Handed)];
        assert_eq!(seen["c-1"].last, 7);
        assert_eq!(seen["c-1"].texts, BTreeMap::from(open));
        assert_eq!(
            seen["c-2"],
            ChatRecord {
                last: 2,
                ..ChatRecord::default()
            }
        );
        let card = |seq, said: Option<&str>| NotedCard {
            seq,
            said: said.map(str::to_owned),
        };
        assert_eq!(read.cards["m-1"], card(12, None));
        assert_eq!(read.cards["m-2"], card(13, Some("Done.")));
        let again = serde_json::to_string(&read).expect("the new form");
        assert_eq!(
            serde_json::from_str::<Unhandled>(&again).expect("a new file"),
            read
        );
    }
}
