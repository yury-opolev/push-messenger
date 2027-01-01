//! Reads from the server what an attached session missed, and the texts that an earlier run did not
//! finish. Each chat is read as a whole or not at all: then the next connection reads it again.

use std::collections::{BTreeMap, HashMap, HashSet};

use push_sdk::{ConversationId, Message, UserId};

use super::ledger::{Mark, is_text};
use crate::core::placing::asking::is_away;
use crate::core::placing::left::read;
use crate::core::placing::lost::{Lost, accepted};
use crate::core::{RETRY_LONGEST, retry_delay};
use crate::messenger::Messenger;
use crate::unhandled::{ChatRecord, Stage};

/// The most texts of one chat that a session gets when it comes back: the newest ones, those of an
/// earlier run included.
const MISSED: usize = 20;
/// The same for a chat with another session of the owner, which may write so much in 5 minutes.
const MISSED_OF_SESSION: usize = 150;
/// What the chats with own sessions bring together. Each brings [`MISSED`] all the same.
const MISSED_OF_SESSIONS: usize = 200;
/// How often to ask for the list of sessions.
const LIST_TRIES: u32 = 3;
/// A range of a chat is read in parts of this size, and only so many of them.
const PART: i64 = 100;
const PARTS: usize = 20;

/// The texts of an earlier run that are not finished.
pub(super) type Open = HashMap<ConversationId, BTreeMap<i64, Stage>>;

/// What to read.
pub(super) struct Question {
    pub(super) me: UserId,
    pub(super) owner: UserId,
    /// `None` at the first look: then nothing is missed.
    pub(super) records: Option<HashMap<ConversationId, ChatRecord>>,
    pub(super) open: Open,
}

/// What the server has for this session.
pub(in crate::core) struct Missed {
    /// `None`: it does not say which chats there are.
    pub(super) chats: Option<Vec<ChatMissed>>,
    /// What could not be read now.
    pub(super) open: Open,
    /// Texts of an earlier run that the server has no more.
    pub(super) gone: Vec<Mark>,
}

/// What the server has of one chat.
pub(super) struct ChatMissed {
    pub(super) chat: ConversationId,
    /// The `seq` of its last entry.
    pub(super) last: i64,
    /// `None`: it does not give the chat.
    pub(super) found: Option<Found>,
}

#[derive(Default)]
pub(super) struct Found {
    /// What the session is to get, oldest first.
    pub(super) texts: Vec<Message>,
    /// How many older texts of each sender it does not get.
    left_out: BTreeMap<UserId, usize>,
    /// Of those, the owner's, and how many of whom else.
    pub(super) own_left_out: usize,
    pub(super) others_left_out: Lost,
    /// What the program had when the earlier run ended.
    pub(super) cut: Vec<Cut>,
    /// The texts of the earlier run that are left out, or that the server has no more.
    pub(super) gone: Vec<i64>,
}

/// A text that does not run again, and for which nobody heard an end.
pub(super) struct Cut {
    pub(super) message: Message,
    pub(super) has_begun: bool,
    /// The handle of its writer, when that is not the owner.
    pub(super) writer: Option<String>,
}

impl Question {
    pub(super) async fn ask<M: Messenger>(mut self, messenger: &M) -> Missed {
        let Some(chats) = chats(messenger).await else {
            return Missed {
                chats: None,
                open: self.open,
                gone: Vec::new(),
            };
        };
        let mut room = Room {
            sessions: self.sessions(messenger, &chats).await,
            left: MISSED_OF_SESSIONS,
        };
        let (mut read, mut unread) = (Vec::new(), Open::new());
        for (chat, last) in chats {
            let open = self.open.remove(&chat).unwrap_or_default();
            let found = self.chat(messenger, (chat, last), &open, &room).await;
            room.take(found.as_ref());
            if found.is_none() {
                unread.insert(chat, open);
            }
            read.push(ChatMissed { chat, last, found });
        }
        let gone = self.open.into_iter();
        let gone = gone.flat_map(|(chat, texts)| texts.into_keys().map(move |seq| (chat, seq)));
        Missed {
            chats: Some(read),
            open: unread,
            gone: gone.collect(),
        }
    }

    /// The owner's other sessions, when a chat may have more than any other chat would bring.
    async fn sessions<M: Messenger>(
        &self,
        messenger: &M,
        chats: &[(ConversationId, i64)],
    ) -> HashSet<UserId> {
        let may_have_many = |(chat, last): &(ConversationId, i64)| {
            let record = self.records.as_ref().and_then(|records| records.get(chat));
            let (read, open) = record.map_or((0, 0), |record| (record.last, record.texts.len()));
            let missed = usize::try_from(last - read).unwrap_or_default();
            missed + open > MISSED
        };
        if self.records.is_none() || !chats.iter().any(may_have_many) {
            return HashSet::new();
        }
        for tried in 1..=LIST_TRIES {
            match messenger.other_sessions().await {
                Ok(sessions) => return sessions.iter().map(|session| session.user_id).collect(),
                Err(error) if is_away(&error) && error.code() != "rate_limited" => {}
                Err(_) => break,
            }
            tokio::time::sleep(retry_delay(tried).unwrap_or(RETRY_LONGEST)).await;
        }
        tracing::warn!(event = "sessions_unknown");
        HashSet::new()
    }

    async fn chat<M: Messenger>(
        &self,
        messenger: &M,
        (chat, last): (ConversationId, i64),
        open: &BTreeMap<i64, Stage>,
        room: &Room,
    ) -> Option<Found> {
        let mut found = Found::default();
        for (&seq, stage) in open {
            let texts = read(messenger, chat, (seq, seq)).await?;
            match texts.into_iter().find(|text| !text.deleted) {
                None => found.gone.push(seq),
                Some(text) if *stage == Stage::Known => found.texts.push(text),
                Some(message) => found.cut.push(Cut {
                    writer: self.writer(messenger, message.sender_id).await,
                    has_begun: *stage == Stage::Begun,
                    message,
                }),
            }
        }
        if let Some(records) = &self.records {
            let record = records.get(&chat).cloned().unwrap_or_default();
            let newer = self.newer(messenger, (chat, last), &record, room);
            let (newest, older) = newer.await?;
            found.texts.extend(newest);
            older.iter().for_each(|sender| found.leave_out(*sender));
        }
        found.limit(room);
        for (sender, count) in std::mem::take(&mut found.left_out) {
            if sender == self.owner {
                found.own_left_out += count;
            } else {
                let writer = accepted(messenger, sender).await;
                found.others_left_out.push((writer, count));
            }
        }
        Some(found)
    }

    /// The newest texts of a chat that are not in its `record`, and the senders of the older ones.
    async fn newer<M: Messenger>(
        &self,
        messenger: &M,
        (chat, last): (ConversationId, i64),
        record: &ChatRecord,
        room: &Room,
    ) -> Option<(Vec<Message>, Vec<UserId>)> {
        let mut end = last;
        let (mut newest, mut older) = (Vec::new(), Vec::new());
        for _ in 0..PARTS {
            if end <= record.last {
                break;
            }
            let start = (end - PART + 1).max(record.last + 1);
            let texts = read(messenger, chat, (start, end)).await?;
            let is_new = |text: &Message| {
                let is_known = text.seq.is_some_and(|seq| record.texts.contains_key(&seq));
                is_text(text) && !text.deleted && text.sender_id != self.me && !is_known
            };
            let mut texts: Vec<Message> = texts.into_iter().filter(is_new).collect();
            let most = room.of(texts.iter().chain(&newest));
            let kept = texts.split_off(
                (texts.len() + newest.len())
                    .saturating_sub(most)
                    .min(texts.len()),
            );
            newest.splice(..0, kept);
            older.extend(texts.iter().map(|text| text.sender_id));
            end = start - 1;
        }
        if end > record.last {
            tracing::warn!(event = "missed_texts_cut");
        }
        Some((newest, older))
    }

    /// The handle of `user`, unless it is the owner or the server does not say it.
    async fn writer<M: Messenger>(&self, messenger: &M, user: UserId) -> Option<String> {
        if user == self.owner {
            return None;
        }
        let peers = messenger.peers(vec![user]).await.unwrap_or_default();
        let peer = peers.into_iter().find(|peer| peer.user_id == user);
        Some(peer.map_or_else(
            || "another agent".to_owned(),
            |peer| format!("@{}", peer.handle),
        ))
    }
}

/// How many texts a chat brings.
struct Room {
    /// The owner's other sessions.
    sessions: HashSet<UserId>,
    /// What is left for their chats.
    left: usize,
}

impl Room {
    /// The most of a chat with these `texts`. A session is in direct chats only.
    fn of<'a>(&self, mut texts: impl Iterator<Item = &'a Message>) -> usize {
        if texts.any(|text| self.sessions.contains(&text.sender_id)) {
            self.left.clamp(MISSED, MISSED_OF_SESSION)
        } else {
            MISSED
        }
    }

    fn take(&mut self, found: Option<&Found>) {
        let texts = found.map_or(&[][..], |found| &found.texts);
        let is_of_session = |text: &&Message| self.sessions.contains(&text.sender_id);
        self.left = self
            .left
            .saturating_sub(texts.iter().filter(is_of_session).count());
    }
}

impl Found {
    fn leave_out(&mut self, sender: UserId) {
        *self.left_out.entry(sender).or_default() += 1;
    }

    /// What is open and what is new have one limit. The newest stay.
    fn limit(&mut self, room: &Room) {
        self.texts.sort_by_key(|text| text.seq);
        let too_many = self.texts.len().saturating_sub(room.of(self.texts.iter()));
        for text in self.texts.drain(..too_many).collect::<Vec<_>>() {
            self.leave_out(text.sender_id);
            self.gone.extend(text.seq);
        }
    }
}

/// Asks until the server answers; `None` when it refuses.
async fn chats<M: Messenger>(messenger: &M) -> Option<Vec<(ConversationId, i64)>> {
    let mut missed = 0;
    loop {
        match messenger.chats().await {
            Ok(chats) => return Some(chats),
            Err(error) if is_away(&error) => missed += 1,
            Err(error) => {
                tracing::warn!(event = "missed_texts_failed", code = error.code());
                return None;
            }
        }
        tokio::time::sleep(retry_delay(missed).unwrap_or(RETRY_LONGEST)).await;
    }
}
