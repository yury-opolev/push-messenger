//! The texts that still waited when an earlier run of the bridge ended. That run noted
//! only where they are; the server has the texts. Until they are read, newer texts of the
//! same chat wait behind them.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::Duration;

use push_sdk::{ConversationId, Message};
use uuid::Uuid;

use super::asking::is_away;
use super::{Before, ContactDone, Key};
use crate::core::own_agents::undecided::UndecidedTexts;
use crate::core::{Core, Internal, PRIVATE, RETRY_LONGEST, retry_delay};
use crate::messenger::{Messenger, Range};

/// A text left by an earlier run is answered only when it is not older than this.
const ANSWERED_WITHIN: Duration = Duration::from_secs(600);

/// What an earlier run left in a chat.
#[derive(Default)]
struct Left {
    range: Option<Range>,
    /// The texts that the program had and did not decide on.
    undecided: BTreeSet<i64>,
}

/// What the server has of it, oldest first.
pub(in crate::core) struct Read {
    texts: Vec<Message>,
    /// The server did not say whether it has these.
    unread: BTreeSet<i64>,
}

impl Left {
    async fn read<M: Messenger>(self, messenger: &M, chat: ConversationId) -> Read {
        let mut texts = Vec::new();
        if let Some(range) = self.range {
            texts = read(messenger, chat, range).await.unwrap_or_default();
        }
        let mut unread = BTreeSet::new();
        // One by one: what is between them is handled.
        for seq in self.undecided {
            match read(messenger, chat, (seq, seq)).await {
                Some(found) => texts.extend(found),
                None => drop(unread.insert(seq)),
            }
        }
        texts.sort_by_key(|text| text.seq);
        Read { texts, unread }
    }
}

impl<M: Messenger> Core<M> {
    /// Reads the texts an earlier run left, in the background.
    pub(in crate::core) fn take_up_left(&mut self) {
        let noted = self.state.get().unhandled;
        let mut chats: HashMap<ConversationId, Left> = HashMap::new();
        // For an attached session these are only what an older version left: it has a record of
        // each other text (see `reading::ledger`).
        for (conversation, range) in noted.waiting {
            let Ok(id) = Uuid::parse_str(&conversation) else {
                continue;
            };
            let conversation = ConversationId(id);
            chats.entry(conversation).or_default().range = Some(range);
            self.reads.block_left(conversation, range.0);
        }
        let mut undecided = UndecidedTexts::load(&noted.undecided);
        undecided.leave_given(|mark| self.reads.was_given(mark));
        self.contacts.waiting.undecided = undecided;
        for (conversation, seq) in self.contacts.waiting.undecided.marks() {
            let left = chats.entry(conversation).or_default();
            left.undecided.insert(seq);
            self.reads.hold((conversation, seq));
        }
        for (conversation, left) in chats {
            self.contacts.waiting.left.insert(conversation, left.range);
            let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
            tokio::spawn(async move {
                let texts = tokio::select! {
                    () = internal.closed() => return,
                    texts = left.read(messenger.as_ref(), conversation) => texts,
                };
                let done = ContactDone::Before(Before::Left(conversation, texts));
                let _ = internal.send(Internal::Contact(done));
            });
        }
    }

    /// The texts an earlier run left are read: each is handled like a new one, unless the
    /// server delivered it to this run too. One that is too old goes on without its text,
    /// and is counted if the backend would have got it. One that waited for a decision is
    /// never too old.
    pub(super) async fn left_read(&mut self, conversation: ConversationId, read: Read) {
        let Read { texts, unread } = read;
        tracing::info!(event = "left_texts_read", count = texts.len());
        self.forget_deleted(conversation, &texts, &unread);
        let range = self.contacts.waiting.left.get(&conversation).copied();
        let first = range.flatten().map(|range| range.0);
        // A read that failed, or was cut, lacks it: it holds then.
        let is_found = texts.iter().any(|text| text.seq == first);
        self.record_left(conversation, &texts);
        let oldest = self.clock.ago_us(ANSWERED_WITHIN);
        for mut text in texts {
            let undecided = &self.contacts.waiting.undecided;
            let mark = (conversation, text.seq.unwrap_or_default());
            if undecided.last_word(mark).is_some() {
                self.repeat_last_word(mark, &text);
                continue;
            }
            let is_old = text.server_ts.is_some_and(|stored| stored < oldest)
                && !undecided.has(conversation, text.seq);
            if is_old && text.body.as_deref() != Some(PRIVATE) {
                text.body = None;
                text.attachments.clear();
            }
            self.handle(text).await;
        }
        self.contacts.waiting.left.remove(&conversation);
        self.reads.left_is_read(conversation, is_found);
        self.go_on(|(_, chat)| chat == conversation).await;
    }

    /// The server does not say who wrote the undecided texts of a chat, so nobody can decide on
    /// them now. They stay noted for the next start.
    pub(super) fn leave_undecided(&mut self, key: Key) {
        let waiting = &mut self.contacts.waiting;
        let Some(chat) = waiting.chats.get_mut(&key) else {
            return;
        };
        let texts = std::mem::take(&mut chat.texts);
        let is_undecided = |text: &Message| waiting.undecided.has(key.1, text.seq);
        let (left, others): (VecDeque<_>, VecDeque<_>) = texts.into_iter().partition(is_undecided);
        chat.texts = others;
        if !left.is_empty() {
            tracing::warn!(event = "undecided_texts_left", count = left.len());
        }
        for seq in left.into_iter().filter_map(|text| text.seq) {
            self.reads.hold((key.1, seq));
        }
    }

    /// Forgets the undecided texts that the server has no more.
    fn forget_deleted(
        &mut self,
        conversation: ConversationId,
        texts: &[Message],
        unread: &BTreeSet<i64>,
    ) {
        for (chat, seq) in self.contacts.waiting.undecided.marks() {
            let is_it = |text: &Message| text.seq == Some(seq) && !text.deleted;
            if chat == conversation && !unread.contains(&seq) && !texts.iter().any(is_it) {
                self.forget_text(chat, Some(seq));
            }
        }
    }
}

/// Asks until the server answers; `None` when it refuses.
pub(in crate::core) async fn read<M: Messenger>(
    messenger: &M,
    conversation: ConversationId,
    range: Range,
) -> Option<Vec<Message>> {
    let mut missed = 0;
    loop {
        match messenger.texts_in(conversation, range).await {
            Ok(texts) => return Some(texts),
            Err(error) if is_away(&error) => missed += 1,
            Err(error) => {
                tracing::warn!(event = "left_texts_failed", code = error.code());
                return None;
            }
        }
        tokio::time::sleep(retry_delay(missed).unwrap_or(RETRY_LONGEST)).await;
    }
}
