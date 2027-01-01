//! One small record for each text of an attached session, as `state.json` has it. Three rules
//! follow from it. A text whose turn began never runs again by itself. One that the program did not
//! get comes at the next start. No position passes a text that is not in the record.

use std::collections::{BTreeMap, HashMap, HashSet};

use push_sdk::{ConversationId, Message, MessageKind};
use uuid::Uuid;

use crate::unhandled::{ChatRecord, Stage, Unhandled};

/// A chat and the `seq` of a text in it.
pub(in crate::core) type Mark = (ConversationId, i64);

#[derive(Default)]
pub(super) struct Ledger {
    /// `None` before the first look: what is there then is old.
    chats: Option<HashMap<ConversationId, ChatRecord>>,
    /// The chats that the server did not give at the last look. Something may be missing there.
    unread: HashSet<ConversationId>,
    /// The server did not even say which chats there are.
    is_blind: bool,
}

impl Ledger {
    pub(super) fn load(noted: &Unhandled) -> Self {
        let chats = noted.seen.as_ref().map(|seen| {
            let chats = seen.iter().filter_map(|(chat, record)| {
                Some((ConversationId(Uuid::parse_str(chat).ok()?), record.clone()))
            });
            chats.collect()
        });
        Self {
            chats,
            ..Self::default()
        }
    }

    pub(super) fn noted(&self) -> Option<BTreeMap<String, ChatRecord>> {
        let chats = self.chats.as_ref()?.iter();
        Some(
            chats
                .map(|(chat, record)| (chat.to_string(), record.clone()))
                .collect(),
        )
    }

    pub(super) fn chats(&self) -> Option<&HashMap<ConversationId, ChatRecord>> {
        self.chats.as_ref()
    }

    /// The first look: these messages came after it began, so they are new.
    pub(super) fn begin(&mut self, messages: &[Message]) {
        if self.chats.is_some() {
            return;
        }
        self.chats = Some(HashMap::new());
        for message in messages.iter().filter(|message| is_text(message)) {
            if let Some(seq) = message.seq {
                self.add((message.conversation_id, seq));
            }
        }
    }

    pub(super) fn is_known(&self) -> bool {
        self.chats.is_some()
    }

    /// Takes `message` into the record. `false`: it is a text that the record has done with, or
    /// that the program has already.
    pub(super) fn arrives(&mut self, message: &Message) -> bool {
        let (chat, Some(seq)) = (message.conversation_id, message.seq) else {
            return true;
        };
        let has_gap = self.has_gap(chat);
        let Some(chats) = &mut self.chats else {
            return true;
        };
        let record = chats.entry(chat).or_insert_with(|| ChatRecord {
            last: if has_gap { 0 } else { seq - 1 },
            ..ChatRecord::default()
        });
        let is_new = seq > record.last;
        if is_text(message) {
            match record.texts.get(&seq) {
                Some(stage) => return *stage == Stage::Known,
                None if !is_new => return false,
                None => drop(record.texts.insert(seq, Stage::Known)),
            }
        }
        if !has_gap {
            record.last = record.last.max(seq);
        }
        true
    }

    /// The text at `mark` is known from now on.
    pub(super) fn add(&mut self, (chat, seq): Mark) {
        if let Some(chats) = &mut self.chats {
            let texts = &mut chats.entry(chat).or_default().texts;
            texts.entry(seq).or_insert(Stage::Known);
        }
    }

    /// All of `chat` up to `last` is in the record.
    pub(super) fn is_read(&mut self, chat: ConversationId, last: i64) {
        if let Some(chats) = &mut self.chats {
            let record = chats.entry(chat).or_default();
            record.last = record.last.max(last);
            let last = record.last;
            let is_needed = |seq: i64, stage: Stage| seq > last || stage != Stage::Done;
            record.texts.retain(|seq, stage| is_needed(*seq, *stage));
        }
    }

    /// The server did not give these chats, or `None`: not even the list. The next look reads from
    /// the same place.
    pub(super) fn miss(&mut self, chats: Option<HashSet<ConversationId>>) {
        self.is_blind = chats.is_none();
        self.unread = chats.unwrap_or_default();
    }

    fn has_gap(&self, chat: ConversationId) -> bool {
        self.is_blind || self.unread.contains(&chat)
    }

    /// The first `seq` of `chat` that the bridge may not have.
    pub(super) fn gap(&self, chat: ConversationId) -> Option<i64> {
        let record = self.chats.as_ref()?.get(&chat);
        self.has_gap(chat)
            .then(|| record.map_or(0, |record| record.last) + 1)
    }

    pub(super) fn stage(&self, (chat, seq): Mark) -> Option<Stage> {
        let record = self.chats.as_ref()?.get(&chat)?;
        record.texts.get(&seq).copied()
    }

    /// Only for a text that is in the record and not done.
    pub(super) fn set(&mut self, (chat, seq): Mark, stage: Stage) {
        let record = self.chats.as_mut().and_then(|chats| chats.get_mut(&chat));
        let noted = record.and_then(|record| record.texts.get_mut(&seq));
        if let Some(noted) = noted.filter(|noted| **noted != Stage::Done) {
            *noted = stage;
        }
    }

    pub(super) fn finish(&mut self, mark: Mark) {
        self.set(mark, Stage::Done);
        let (chat, seq) = mark;
        let record = self.chats.as_mut().and_then(|chats| chats.get_mut(&chat));
        if let Some(record) = record.filter(|record| seq <= record.last) {
            record.texts.remove(&seq);
        }
    }
}

pub(super) fn is_text(message: &Message) -> bool {
    message.kind == MessageKind::Text
}
