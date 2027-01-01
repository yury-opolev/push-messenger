//! Contacts' texts on their way to the backend. Three things must be known about a text
//! first: the server's word that its sender is an accepted contact, that it is in their
//! direct chat and not in a group, and the sender's profile. "Could not ask" is none of
//! the answers. A text waits here until they are known ([`asking`] asks in the background,
//! so that the owner is never held up), and until the backend has taken the contact's text
//! before it. The texts of a chat go on in the order they came. Few texts may wait. The
//! owner hears of those that got lost ([`lost`]); nothing is said in the chat, which may
//! be a group.

pub(super) mod asking;
pub(super) mod left;
pub(super) mod lost;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use push_sdk::{ContactState, ConversationId, Event, Message, UserId};
use tokio::sync::oneshot;

use super::contacts::ContactChat;
use super::own_agents::Recipient;
use super::own_agents::undecided::UndecidedTexts;
use super::reading::ledger::Mark;
use super::{Core, Internal};
use crate::backend::{BackendError, Taken};
use crate::messenger::{Messenger, Range};
use asking::{Facts, Question};
use lost::Lost;

/// What may wait of one contact, and of all of them together.
const CONTACT_ROOM: Room = Room {
    texts: 20,
    bytes: 256 * 1024,
};
/// The owner's other sessions write a lot while this one is busy: as much as the server lets through
/// in 5 minutes.
const SESSION_ROOM: Room = Room {
    texts: 150,
    bytes: 1024 * 1024,
};
const WHOLE_ROOM: Room = Room {
    texts: 200,
    bytes: 2 * 1024 * 1024,
};
/// Whoever has more waiting than [`CONTACT_ROOM`] gets no more than this of the whole. The rest is
/// for those who write less.
const SHARED_ROOM: Room = Room {
    texts: 160,
    bytes: 1536 * 1024,
};

/// A sender and the chat they wrote in.
type Key = (UserId, ConversationId);

#[derive(Default)]
struct Room {
    texts: usize,
    bytes: usize,
}

impl Room {
    /// What `messages` take.
    fn taken<'a>(messages: impl Iterator<Item = &'a Message>) -> Self {
        messages.fold(Self::default(), |taken, message| Self {
            texts: taken.texts + 1,
            bytes: taken.bytes + size(message),
        })
    }

    /// Whether `message` still fits beside what is `taken`.
    fn holds(&self, taken: &Self, message: &Message) -> bool {
        taken.texts < self.texts && taken.bytes + size(message) <= self.bytes
    }
}

fn size(message: &Message) -> usize {
    message.body.as_ref().map_or(0, String::len)
}

/// `text` was missed while the session was offline.
fn is_late(late: &HashSet<Mark>, text: &Message) -> bool {
    let mark = text.seq.map(|seq| (text.conversation_id, seq));
    mark.is_some_and(|mark| late.contains(&mark))
}

/// The texts that wait, by sender and chat.
#[derive(Default)]
pub(super) struct Waiting {
    chats: HashMap<Key, Chat>,
    /// The contacts whose last text the backend has not taken yet.
    untaken: HashSet<UserId>,
    /// The chats whose texts of an earlier run are not read yet (see [`left`]).
    left: HashMap<ConversationId, Option<Range>>,
    /// The texts of other sessions that the program has not decided on.
    pub(super) undecided: UndecidedTexts,
    /// The texts lost since `state.json` was written, by sender.
    lost: BTreeMap<UserId, usize>,
    /// The last write of where texts wait failed. It is logged once, not at each tick.
    is_save_failing: bool,
    /// The same for marking the lost texts as told (see [`lost`]).
    is_telling_failing: bool,
}

#[derive(Default)]
struct Chat {
    /// Oldest first.
    texts: VecDeque<Message>,
    /// A question about the chat is on its way.
    is_asked: bool,
}

impl Waiting {
    /// The backend has taken every contact's text given to it.
    pub(super) fn has_nothing_untaken(&self) -> bool {
        self.untaken.is_empty()
    }

    /// The `late` ones take no room from live texts: each look at a chat brings only so many.
    fn has_room(&self, room: &Room, message: &Message, late: &HashSet<Mark>) -> bool {
        let user = message.sender_id;
        let own = self.chats.iter().filter(|((sender, _), _)| *sender == user);
        // Those of an earlier run have their place already.
        let is_new = |text: &&Message| {
            !self.undecided.has(text.conversation_id, text.seq) && !is_late(late, text)
        };
        let own = Room::taken(own.flat_map(|(_, chat)| &chat.texts).filter(is_new));
        let all = self.chats.values().flat_map(|chat| &chat.texts);
        let all = Room::taken(all.filter(is_new));
        let whole = if CONTACT_ROOM.holds(&own, message) {
            &WHOLE_ROOM
        } else {
            &SHARED_ROOM
        };
        room.holds(&own, message) && whole.holds(&all, message)
    }

    /// Says when writing `state.json` starts to fail, and when it works again.
    fn note_save(&mut self, is_failing: bool) {
        if is_failing == self.is_save_failing {
            return;
        }
        self.is_save_failing = is_failing;
        if is_failing {
            tracing::warn!(event = "state_save_failed");
        } else {
            tracing::info!(event = "state_save_works");
        }
    }

    /// `count` texts of `user` will not reach the backend.
    pub(super) fn lose(&mut self, user: UserId, count: usize) {
        if count > 0 {
            *self.lost.entry(user).or_default() += count;
        }
    }

    /// The texts of an earlier run in `chat` have a record each. They still go first.
    pub(super) fn left_is_recorded(&mut self, chat: ConversationId) {
        if let Some(range) = self.left.get_mut(&chat) {
            *range = None;
        }
    }

    /// Where texts wait, as `state.json` notes it. With `has_record`, each text here is noted by
    /// itself.
    fn ranges(&self, has_record: bool) -> BTreeMap<String, Range> {
        let here = self.chats.iter().filter(|_| !has_record);
        let here = here.filter_map(|((_, conversation), chat)| {
            // The undecided ones are noted one by one.
            let is_new = |text: &&Message| !self.undecided.has(*conversation, text.seq);
            let mut texts = chat.texts.iter().filter(is_new);
            let first = texts.next()?;
            let (first, last) = (first.seq?, texts.next_back().unwrap_or(first).seq?);
            Some((conversation, (first, last)))
        });
        let mut ranges = BTreeMap::new();
        let left = self.left.iter().filter_map(|(id, at)| Some((id, (*at)?)));
        for (conversation, (first, last)) in here.chain(left) {
            let range = ranges
                .entry(conversation.to_string())
                .or_insert((first, last));
            *range = (first.min(range.0), last.max(range.1));
        }
        ranges
    }
}

/// What was done for a contact in the background.
pub(super) enum ContactDone {
    /// The backend has taken a contact's text.
    Taken(UserId, Option<(ConversationId, i64)>),
    /// The backend is done with a contact's text.
    Prompted {
        chat: ContactChat,
        text: Option<Mark>,
        result: Result<(), BackendError>,
    },
    /// What the server said about a chat's texts; `None`: it does not say.
    Asked { key: Key, facts: Option<Facts> },
    /// The server answered about what an earlier run left.
    Before(Before),
    /// Who wrote the texts that were lost.
    Named(Lost),
    /// A message's files were received, in the background, for the owner or a contact.
    Files(super::files::Arrived),
    /// Whom the message of the waiting request `id` is for; `None`: nobody says.
    RecipientChecked {
        id: u64,
        recipient: Option<Recipient>,
    },
    /// Whether a sender is still the owner's own agent.
    OwnAgentChecked(super::own_agents::turn::Checked),
}

/// What an earlier run left, as the server has it.
pub(super) enum Before {
    /// Texts that waited in a chat.
    Left(ConversationId, left::Read),
    /// The sender of a text whose last word is to go out again.
    LastWord(super::own_agents::undecided::Asked),
    /// What an attached session missed.
    Missed(super::reading::asking::Missed),
    /// A card is known here now, if the server has it. `false`: the server does not say.
    OldCard(push_sdk::ClientMsgId, bool),
}

impl<M: Messenger> Core<M> {
    async fn before_read(&mut self, before: Before) {
        match before {
            Before::Left(conversation, texts) => self.left_read(conversation, texts).await,
            Before::LastWord(asked) => self.last_word_asked(asked),
            Before::Missed(missed) => self.missed_read(missed).await,
            Before::OldCard(card, is_read) => self.old_card_read(card, is_read),
        }
    }

    pub(super) async fn contact_done(&mut self, done: ContactDone) {
        match done {
            ContactDone::Taken(user, mark) => {
                if let Some(mark) = mark {
                    self.text_taken(mark);
                }
                self.contacts.waiting.untaken.remove(&user);
                self.go_on(|(writer, _)| writer == user).await;
            }
            ContactDone::Prompted { chat, text, result } => {
                self.contact_prompted(chat, text, result).await;
            }
            ContactDone::Asked { key, facts } => self.asked(key, facts).await,
            ContactDone::Before(before) => self.before_read(before).await,
            ContactDone::Named(lost) => self.lost_named(lost),
            ContactDone::Files(arrived) => self.files_arrived(arrived).await,
            ContactDone::OwnAgentChecked(checked) => self.own_agent_checked(checked),
            ContactDone::RecipientChecked { id, recipient } => {
                self.recipient_checked(id, recipient).await;
            }
        }
    }

    /// A text from someone other than the owner, with a backend that takes contacts: an
    /// accepted contact's text in their direct conversation reaches the backend when the
    /// inbound policy lets them; anyone else is a stranger.
    pub(super) async fn contact_message(&mut self, message: Message) {
        let key = (message.sender_id, message.conversation_id);
        self.keep(message);
        self.drain(key).await;
    }

    /// Lets `message` wait in its place; it is lost when there is no room.
    fn keep(&mut self, message: Message) {
        let key = (message.sender_id, message.conversation_id);
        let message = self.lighten(message);
        let is_session = self.session_peer(key.0).is_some();
        let room = if is_session {
            &SESSION_ROOM
        } else {
            &CONTACT_ROOM
        };
        let waiting = &mut self.contacts.waiting;
        let late = self.reads.late();
        let has_place = waiting.undecided.has(key.1, message.seq) || is_late(late, &message);
        if !has_place && !waiting.has_room(room, &message, late) {
            tracing::warn!(event = "contact_text_no_room");
            waiting.lose(key.0, usize::from(message.body.is_some()));
            return self.hold_text(key.1, message.seq);
        }
        self.reads.waits(&message);
        let waiting = &mut self.contacts.waiting;
        let texts = &mut waiting.chats.entry(key).or_default().texts;
        let place = texts.partition_point(|kept| kept.seq <= message.seq);
        texts.insert(place, message);
    }

    /// Writes down where texts wait, for the next run if this one ends too soon, and the
    /// lost ones. What cannot be written now is written later.
    pub(super) fn note_unhandled(&mut self) {
        let (reads, owner) = (&self.reads, self.conversation);
        let waiting = &mut self.contacts.waiting;
        let (ranges, lost) = (waiting.ranges(reads.knows_progress()), &waiting.lost);
        let undecided = waiting.undecided.noted();
        let written = self.state.update(|state| {
            let before = state.unhandled.clone();
            state.unhandled.waiting = ranges;
            state.unhandled.undecided = undecided;
            for (user, count) in lost {
                *state.unhandled.lost.entry(user.to_string()).or_default() += count;
            }
            reads.note(&mut state.unhandled, owner);
            // Only a change is written to the file.
            state.unhandled != before
        });
        match written {
            Ok(is_written) => {
                waiting.lost.clear();
                if is_written {
                    waiting.note_save(false);
                } else {
                    // Nothing is left to write: a later failure is a new one.
                    waiting.is_save_failing = false;
                }
            }
            Err(_) => waiting.note_save(true),
        }
    }

    /// Texts that waited are handled. A next run must not take them up again; most waited
    /// too short to be noted, and need no write.
    fn note_handled(&mut self) {
        if !self.state.get().unhandled.waiting.is_empty() {
            self.note_unhandled();
        }
    }

    /// The next text of `user` waits until the backend drops the result.
    pub(super) fn next_waits_until_taken(
        &mut self,
        user: UserId,
        mark: Option<(ConversationId, i64)>,
    ) -> Taken {
        self.contacts.waiting.untaken.insert(user);
        let (taken, dropped) = oneshot::channel();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let _ = dropped.await;
            let _ = internal.send(Internal::Contact(ContactDone::Taken(user, mark)));
        });
        taken
    }

    /// An edit or a delete reaches a text that waits. Any other event goes on.
    pub(super) fn on_other(&mut self, event: Event) {
        match event {
            Event::MessageEdited(message) | Event::MessageDeleted(message) => {
                self.is_written(message.client_msg_id, true);
                self.card_changed(&message);
                self.changed_behind(&message);
                self.changed(message);
            }
            other => self.on_audit(other),
        }
    }

    fn changed(&mut self, message: Message) {
        // A deleted text holds no longer, also when it was dropped before.
        if message.deleted {
            self.forget_text(message.conversation_id, message.seq);
        }
        let key = (message.sender_id, message.conversation_id);
        let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
            return;
        };
        let is_kept = |kept: &Message| kept.client_msg_id == message.client_msg_id;
        let Some(index) = chat.texts.iter().position(is_kept) else {
            return;
        };
        chat.texts.remove(index);
        if !message.deleted {
            self.keep(message);
        }
    }

    /// `message` with only what is needed of it: no text when it could not reach the
    /// backend anyway.
    fn lighten(&self, mut message: Message) -> Message {
        let sender = self.known_peer(message.sender_id);
        let unsure =
            self.intake.messages == push_sdk::InboundPolicy::OwnerAgents && sender.is_none();
        if !unsure && !self.inbound_allows(sender) {
            message.body = None;
            message.attachments.clear();
        }
        for attachment in &mut message.attachments {
            attachment.thumbnail = Vec::new();
        }
        message
    }

    /// Something goes before the texts of a chat: older ones that are not read yet, or one
    /// the backend has not taken yet, or as many as may wait in the program.
    fn is_held(&self, (user, conversation): Key) -> bool {
        let waiting = &self.contacts.waiting;
        waiting.left.contains_key(&conversation)
            || waiting.untaken.contains(&user)
            || waiting.undecided.is_full(conversation)
    }

    /// Whether a text is in its sender's direct chat, once enough is known to decide on
    /// it; `None` until then. (`false` too when the sender is no contact.)
    fn placed(&self, (user, conversation): Key) -> Option<bool> {
        if self.contacts.fresh_state(user)?.0 != ContactState::Accepted {
            return Some(false);
        }
        let is_direct = *self.contacts.conversations.get(&user)? == conversation;
        if is_direct {
            self.fresh_peer(user)?;
        }
        Some(is_direct)
    }

    pub(super) async fn go_on(&mut self, is_meant: impl Fn(Key) -> bool) {
        let keys = self.contacts.waiting.chats.keys().copied();
        let keys: Vec<Key> = keys.filter(|key| is_meant(*key)).collect();
        for key in keys {
            self.drain(key).await;
        }
    }

    /// Hands on the texts of a chat, oldest first, as far as that is possible now.
    async fn drain(&mut self, key: Key) {
        while !self.is_held(key) {
            let is_direct = self.placed(key);
            let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
                return;
            };
            let text = is_direct.and_then(|direct| Some((chat.texts.pop_front()?, direct)));
            if let Some((text, is_direct)) = text {
                // Before it goes on: no text is taken up twice.
                self.note_handled();
                let seq = text.seq;
                let origin = self.origin_of(&text);
                self.contacts.waiting.undecided.learn(key.1, origin);
                let has_files = text.attachments.iter().any(crate::files::is_file);
                self.decide(text, is_direct).await;
                self.hold_unless_handed(key.1, seq);
                self.settle_unless_given(key, seq.filter(|_| !has_files));
            } else if chat.is_asked {
                return;
            } else if chat.texts.is_empty() {
                self.contacts.waiting.chats.remove(&key);
            } else {
                return self.ask_about(key);
            }
        }
    }

    fn ask_about(&mut self, key: Key) {
        let (user, conversation) = key;
        let known = self.contacts.conversations.get(&user);
        let facts = Facts {
            state: self.contacts.fresh_state(user),
            direct: known.map(|known| *known == conversation),
            peer: self.fresh_peer(user),
            is_profile_unread: false,
        };
        let mut fallback = self.known_peer(user).cloned();
        if let Some(peer) = &mut fallback {
            // That was true at another time.
            peer.connected_since_ms = None;
        }
        let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
            return;
        };
        chat.is_asked = true;
        let question = Question {
            key,
            needs_profile: self.intake.messages == push_sdk::InboundPolicy::OwnerAgents,
            fallback,
            owner: self.owner_of_sessions(),
        };
        question.ask(facts, self.messenger.clone(), self.internal.clone());
    }

    async fn asked(&mut self, key: Key, facts: Option<Facts>) {
        let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
            return;
        };
        chat.is_asked = false;
        let Some(facts) = facts else {
            return self.give_up(key);
        };
        let (user, conversation) = key;
        if facts.direct == Some(false) {
            tracing::debug!(event = "contact_message_ignored", count = chat.texts.len());
            let dropped: Vec<Option<i64>> = chat.texts.drain(..).map(|text| text.seq).collect();
            self.note_handled();
            for seq in dropped {
                self.forget_text(conversation, seq);
            }
        }
        if facts.direct == Some(true) {
            self.contacts.conversations.insert(user, conversation);
        }
        if facts.is_profile_unread {
            self.leave_undecided(key);
        }
        if let Some(peer) = facts.peer {
            self.contacts.learn_answer(user, peer);
        }
        if let Some((state, at)) = facts.state {
            self.contacts.learn_state(user, state, at);
        }
        self.drain(key).await;
    }

    /// The server answers, but not what must be known: the texts are lost.
    fn give_up(&mut self, key: Key) {
        let Some(chat) = self.contacts.waiting.chats.remove(&key) else {
            return;
        };
        let count = chat.texts.iter().filter(|text| text.body.is_some()).count();
        tracing::warn!(event = "contact_text_unplaced", count);
        self.contacts.waiting.lose(key.0, count);
        self.note_handled();
        for text in chat.texts {
            self.hold_text(key.1, text.seq);
        }
    }

    /// The user's profile as read lately (`None` inside: hidden), and when.
    fn fresh_peer(&self, user: UserId) -> Option<asking::Profile> {
        let known = self.contacts.peers.get(&user)?;
        self.is_peer_fresh(user).then(|| known.clone())
    }
}

#[cfg(test)]
pub(super) mod saving_tests;
#[cfg(test)]
mod tests;
