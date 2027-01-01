//! What a person wrote, and how far the bridge marks it read. A text holds the position
//! back until the agent took it or the bridge answered it in the same chat, also across
//! restarts. Positions are cumulative, so none goes past such a text.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use push_bridge_control::PeekKind;
use push_sdk::{ClientMsgId, ConversationId, DeviceId, Message};
use uuid::Uuid;

use super::Core;
use crate::backend::Delivery;
use crate::messenger::Messenger;
use crate::render::reply_bodies;
use crate::unhandled::{NotedCard, OwnerTexts, Unhandled};

pub(in crate::core) mod asking;
pub(in crate::core) mod ledger;
mod missed;
mod prompts;

/// The most chats whose held texts `state.json` notes.
const NOTED_CHATS: usize = 1_000;

#[derive(Default)]
pub(super) struct ReadMarks {
    chats: HashMap<ConversationId, Chat>,
    /// What is with the backend.
    prompts: prompts::Prompts,
    /// The owner's texts that an earlier run left, until the owner was told.
    owner_left: Option<OwnerTexts>,
    /// The message that tells them.
    telling: Option<ClientMsgId>,
    /// The cards that are open on the server. At the start, those that an earlier run left.
    pub(super) cards: HashMap<ClientMsgId, ServerCard>,
    /// The device that had the outbox at the last connection.
    pub(super) device: Option<DeviceId>,
    /// How far an attached session got.
    progress: missed::Progress,
    /// Something changed since it was noted.
    pub(super) is_changed: bool,
    /// The last mark failed, and that is logged.
    is_mark_failing: bool,
}

/// A card that is open on the server.
pub(super) struct ServerCard {
    pub(super) noted: NotedCard,
    /// The edit that closes it, once it is on its way.
    pub(super) edit: Option<ClientMsgId>,
}

#[derive(Default)]
struct Chat {
    /// The texts that wait; `true`: handed to the backend, which has not taken it yet.
    waiting: BTreeMap<i64, bool>,
    /// The texts that nobody will handle.
    dropped: BTreeSet<i64>,
    /// The first text an earlier run left, until it is read again or the owner is told.
    left: Option<i64>,
    /// The highest text taken up or answered.
    done: i64,
    /// The position marked.
    marked: i64,
}

impl Chat {
    fn take(&mut self, seq: i64) {
        self.forget(seq);
        self.done = self.done.max(seq);
    }

    fn drop_text(&mut self, seq: i64) {
        self.waiting.remove(&seq);
        self.dropped.insert(seq);
    }

    /// The text `seq` neither waits nor holds.
    fn forget(&mut self, seq: i64) {
        self.waiting.remove(&seq);
        self.dropped.remove(&seq);
    }

    /// The position to mark now: up to the last text done, before the first that holds and before
    /// the `gap` in what the bridge has.
    fn due(&self, gap: Option<i64>) -> Option<i64> {
        let waiting = self.waiting.keys().next().copied();
        let holds = [waiting, self.dropped.first().copied(), self.left, gap];
        let first = holds.into_iter().flatten().min();
        let position = first.map_or(self.done, |first| self.done.min(first - 1));
        (position > self.marked).then_some(position)
    }
}

impl ReadMarks {
    fn chat(&mut self, conversation: ConversationId) -> &mut Chat {
        self.is_changed = true;
        self.chats.entry(conversation).or_default()
    }

    /// `message` waits.
    pub(super) fn waits(&mut self, message: &Message) {
        if let Some(seq) = message.seq {
            let chat = self.chat(message.conversation_id);
            chat.waiting.entry(seq).or_insert(false);
        }
    }

    /// The backend has `seq`, and says when it takes it.
    pub(super) fn hand_over(&mut self, (conversation, seq): (ConversationId, i64)) {
        self.chat(conversation).waiting.insert(seq, true);
    }

    /// The backend took what was handed to it; nothing for a text that was not.
    fn take_handed(&mut self, (conversation, seq): (ConversationId, i64)) {
        let chat = self.chat(conversation);
        if chat.waiting.get(&seq) == Some(&true) {
            chat.take(seq);
        }
    }

    /// The bridge has the text again, and it is not decided on.
    pub(super) fn take_back(&mut self, (conversation, seq): (ConversationId, i64)) {
        let waiting = &mut self.chat(conversation).waiting;
        if let Some(is_handed) = waiting.get_mut(&seq) {
            *is_handed = false;
        }
    }

    /// Nobody decides on the text now. It stays noted for the next start, and no position passes
    /// it.
    pub(super) fn hold(&mut self, (conversation, seq): (ConversationId, i64)) {
        self.chat(conversation).drop_text(seq);
    }

    /// Nothing is left to do for the text.
    fn finish(&mut self, mark: (ConversationId, i64)) {
        self.is_changed = true;
        self.progress.ledger.finish(mark);
        self.progress.late.remove(&mark);
    }

    /// An earlier run is done with the text that held this one.
    pub(super) fn take_again(&mut self, (conversation, seq): (ConversationId, i64)) {
        self.chat(conversation).take(seq);
    }

    /// Texts of an earlier run, from `first`, are not read again yet.
    pub(super) fn block_left(&mut self, conversation: ConversationId, first: i64) {
        self.chat(conversation).left = Some(first);
    }

    /// They are read; unless the `first` one was among them, it holds for good.
    pub(super) fn left_is_read(&mut self, conversation: ConversationId, is_found: bool) {
        let chat = self.chat(conversation);
        if let Some(first) = chat.left.take()
            && !is_found
        {
            chat.drop_text(first);
        }
    }

    /// Takes over what an earlier run noted: what held then holds now.
    fn load(&mut self, noted: &Unhandled, owner: ConversationId) {
        self.load_progress(noted);
        // With that, what was handed over comes again, and so do the owner's texts.
        let is_known = self.knows_progress();
        let handed = noted.handed.iter().filter(|_| !is_known);
        for (conversation, seq) in noted.held.iter().chain(handed) {
            if let Ok(id) = Uuid::parse_str(conversation) {
                self.chat(ConversationId(id)).drop_text(*seq);
            }
        }
        let cards = noted.cards.iter();
        let cards = cards.filter_map(|(id, card)| {
            let noted = card.clone();
            Some((
                ClientMsgId(id.parse().ok()?),
                ServerCard { noted, edit: None },
            ))
        });
        self.cards = cards.collect();
        self.owner_left = noted.owner.filter(|_| !is_known);
        if let Some(left) = self.owner_left {
            self.block_left(owner, left.first);
        }
    }

    /// Writes what holds into `noted`.
    pub(super) fn note(&self, noted: &mut Unhandled, owner: ConversationId) {
        noted.handed.clear();
        for (conversation, chat) in &self.chats {
            let key = conversation.to_string();
            if let Some((seq, _)) = chat.waiting.iter().find(|(_, is_handed)| **is_handed) {
                noted.handed.insert(key.clone(), *seq);
            }
            let has_room = noted.held.len() < NOTED_CHATS || noted.held.contains_key(&key);
            match chat.dropped.first() {
                Some(&seq) if has_room => drop(noted.held.insert(key, seq)),
                Some(_) => {}
                None => drop(noted.held.remove(&key)),
            }
        }
        noted.owner = self.owner_texts(owner);
        noted.is_program_closed = self.progress.is_program_closed;
        if let Some(seen) = self.progress.ledger.noted() {
            noted.seen = Some(seen);
        }
        let cards = self.cards.iter();
        let cards = cards.map(|(id, card)| (id.to_string(), card.noted.clone()));
        noted.cards = cards.collect();
    }

    /// The owner's texts that nothing was done with, and whose turn did not start.
    fn owner_texts(&self, owner: ConversationId) -> Option<OwnerTexts> {
        let chat = self.chats.get(&owner);
        let waiting = chat.into_iter().flat_map(|chat| chat.waiting.keys());
        let running = self.prompts.running().unwrap_or_default();
        let untouched = waiting.filter(|seq| !running.contains(seq));
        untouched.fold(self.owner_left, |texts, &seq| {
            Some(texts.map_or(
                OwnerTexts {
                    first: seq,
                    last: seq,
                    count: 1,
                },
                |texts| OwnerTexts {
                    first: texts.first.min(seq),
                    last: texts.last.max(seq),
                    count: texts.count + 1,
                },
            ))
        })
    }
}

/// What the owner hears of texts that waited when the bridge stopped.
fn stopped_note(count: usize) -> String {
    let (texts, them) = if count == 1 {
        ("text was", "it")
    } else {
        ("texts were", "them")
    };
    format!("{count} {texts} not handled because the bridge stopped. Please send {them} again.")
}

impl<M: Messenger> Core<M> {
    /// Takes over what an earlier run noted, and tells the owner of the texts it left.
    /// They do not run now: they may be out of date.
    pub(super) fn load_reads(&mut self) {
        let noted = self.state.get().unhandled;
        self.reads.load(&noted, self.conversation);
        self.close_old_cards();
        let Some(left) = self.reads.owner_left else {
            return;
        };
        for body in reply_bodies(None, &stopped_note(left.count)) {
            self.reads.telling = self.send_rich_as(&body, PeekKind::Note);
        }
    }

    /// The owner was told of the texts left: that answers them.
    pub(super) fn left_told(&mut self, message: &Message) {
        self.cut_told(message.client_msg_id);
        if self.reads.telling != Some(message.client_msg_id) {
            return;
        }
        self.reads.telling = None;
        if let Some(left) = self.reads.owner_left.take() {
            let chat = self.reads.chat(self.conversation);
            chat.left = None;
            chat.done = chat.done.max(left.last);
            self.mark_due(self.conversation);
        }
    }

    /// The agent took up, or the bridge answered, the texts `seqs` of `conversation`.
    pub(super) fn read(&mut self, conversation: ConversationId, seqs: &[i64]) {
        for seq in seqs {
            self.reads.chat(conversation).take(*seq);
            self.reads.finish((conversation, *seq));
            // The bridge answered it itself, so no program will say a last word.
            self.settle_text((conversation, *seq), Delivery::Taken);
        }
        self.mark_due(conversation);
    }

    /// [`Self::read`] of the owner's texts.
    pub(super) fn owner_read(&mut self, seqs: &[i64]) {
        self.read(self.conversation, seqs);
    }

    /// The text `seq` was deleted, or is not the bridge's to act on: it holds no longer.
    pub(super) fn forget_text(&mut self, conversation: ConversationId, seq: Option<i64>) {
        if let Some(seq) = seq {
            self.reads.chat(conversation).forget(seq);
            self.reads.finish((conversation, seq));
            self.contacts.waiting.undecided.forget(conversation, seq);
            self.mark_due(conversation);
        }
    }

    /// Nobody will handle the text `seq`: no position passes it.
    pub(super) fn hold_text(&mut self, conversation: ConversationId, seq: Option<i64>) {
        if let Some(seq) = seq {
            self.reads.chat(conversation).drop_text(seq);
            self.reads.finish((conversation, seq));
        }
    }

    /// A contact's text was decided on: unless it was read or handed to the backend, it
    /// never will be.
    pub(super) fn hold_unless_handed(&mut self, conversation: ConversationId, seq: Option<i64>) {
        let chat = self.reads.chat(conversation);
        if seq.is_some_and(|seq| chat.waiting.get(&seq) == Some(&false)) {
            self.hold_text(conversation, seq);
        }
    }

    /// Tells the server how far `conversation` is read. A failure is tried again later and
    /// logged once, until a mark works; it holds nothing up.
    fn mark_due(&mut self, conversation: ConversationId) {
        let gap = self.reads.progress.ledger.gap(conversation);
        let Some(position) = self.reads.chat(conversation).due(gap) else {
            return;
        };
        match self.messenger.mark_read(conversation, position) {
            Ok(()) => {
                self.reads.chat(conversation).marked = position;
                self.reads.is_mark_failing = false;
            }
            Err(error) => {
                if !std::mem::replace(&mut self.reads.is_mark_failing, true) {
                    tracing::warn!(event = "mark_read_failed", code = error.code());
                }
            }
        }
    }
}

#[cfg(test)]
mod ledger_tests;
#[cfg(test)]
mod missed_tests;
#[cfg(test)]
mod program_tests;
