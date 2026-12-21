//! Contacts' texts on their way to the backend. Three things must be known about a text
//! first: the server's word that its sender is an accepted contact, that it is in their
//! direct chat and not in a group, and the sender's profile. "Could not ask" is none of
//! the answers. A text waits here until they are known ([`asking`] asks in the background,
//! so that the owner is never held up), and until the backend has taken the contact's text
//! before it. The texts of a chat go on in the order they came. Few texts may wait. The
//! owner hears of those that got lost ([`lost`]); nothing is said in the chat, which may
//! be a group.

mod asking;
mod left;
mod lost;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use push_sdk::{ContactState, ConversationId, Event, Message, MessageKind, UserId};
use tokio::time::Instant;

use super::Core;
use super::contacts::{CONTACT_FRESH, ContactChat};
use crate::backend::{BackendError, BackendRequest, ContactId};
use crate::messenger::Messenger;
use asking::{Facts, Question};
use lost::Lost;

/// What may wait of one contact, and of all of them together.
const CONTACT_ROOM: Room = Room {
    texts: 20,
    bytes: 256 * 1024,
};
const WHOLE_ROOM: Room = Room {
    texts: 200,
    bytes: 2 * 1024 * 1024,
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

/// The texts that wait, by sender and chat.
#[derive(Default)]
pub(super) struct Waiting {
    chats: HashMap<Key, Chat>,
    /// The contacts whose text the backend is working on.
    busy: HashSet<UserId>,
    /// The chats whose texts of an earlier run are not read yet (see [`left`]).
    left: HashMap<ConversationId, i64>,
    /// What `state.json` says about the texts that wait.
    marked: BTreeMap<String, i64>,
}

#[derive(Default)]
struct Chat {
    /// Oldest first.
    texts: VecDeque<Message>,
    /// The texts that found no room.
    over: usize,
    /// A question about the chat is on its way.
    asking: bool,
    /// The server said that it is not the sender's direct chat.
    elsewhere: bool,
}

impl Waiting {
    fn has_room(&self, user: UserId, message: &Message) -> bool {
        let own = self.chats.iter().filter(|((sender, _), _)| *sender == user);
        let own = Room::taken(own.flat_map(|(_, chat)| &chat.texts));
        let all = Room::taken(self.chats.values().flat_map(|chat| &chat.texts));
        CONTACT_ROOM.holds(&own, message) && WHOLE_ROOM.holds(&all, message)
    }

    /// Puts `message` last in its chat, or counts it there. `false`: there is no room, and
    /// nothing of the chat waits.
    fn keep(&mut self, key: Key, message: Message) -> bool {
        let has_room = self.has_room(key.0, &message);
        if !has_room && !self.chats.contains_key(&key) {
            return false;
        }
        let chat = self.chats.entry(key).or_default();
        if has_room {
            chat.texts.push_back(message);
        } else {
            chat.over += usize::from(is_wanted(&message));
        }
        true
    }

    /// The first text that waits in each chat.
    fn marks(&self) -> BTreeMap<String, i64> {
        let here = self.chats.iter().filter_map(|((_, conversation), chat)| {
            let first = chat.texts.front()?;
            Some((*conversation, first.seq?))
        });
        let left = self
            .left
            .iter()
            .map(|(conversation, seq)| (*conversation, *seq));
        let mut marks = BTreeMap::new();
        for (conversation, seq) in here.chain(left) {
            let earliest = marks.entry(conversation.to_string()).or_insert(seq);
            *earliest = seq.min(*earliest);
        }
        marks
    }

    /// Takes the texts of a chat out.
    fn take_texts(&mut self, conversation: ConversationId) -> Vec<Message> {
        let chats = self.chats.iter_mut();
        let there = chats.filter(|((_, id), _)| *id == conversation);
        there.flat_map(|(_, chat)| chat.texts.drain(..)).collect()
    }

    fn chats_in(&self, conversation: ConversationId) -> Vec<Key> {
        let keys = self.chats.keys().filter(|(_, id)| *id == conversation);
        keys.copied().collect()
    }

    fn chats_of(&self, user: UserId) -> Vec<Key> {
        let keys = self.chats.keys().filter(|(sender, _)| *sender == user);
        keys.copied().collect()
    }
}

/// The message carries a text that the backend may get (see [`Core::lighten`]).
fn is_wanted(message: &Message) -> bool {
    message.kind == MessageKind::Text && message.body.is_some()
}

/// What was done for a contact in the background.
pub(super) enum ContactDone {
    /// The backend is done with a contact's text, one of `writer`'s own.
    Prompted {
        writer: Option<UserId>,
        chat: ContactChat,
        result: Result<(), BackendError>,
    },
    /// What the server said about a chat's texts; `None`: it does not say.
    Asked { key: Key, facts: Option<Facts> },
    /// What an earlier run left in a chat; `None`: the server does not give it.
    Left {
        conversation: ConversationId,
        texts: Option<Vec<Message>>,
    },
    /// Who wrote the texts that were lost.
    Named(Lost),
}

impl<M: Messenger> Core<M> {
    pub(super) async fn contact_done(&mut self, done: ContactDone) {
        match done {
            ContactDone::Prompted {
                writer,
                chat,
                result,
            } => {
                self.contact_prompted(chat, result).await;
                if let Some(user) = writer {
                    self.contacts.waiting.busy.remove(&user);
                    self.go_on(user).await;
                }
            }
            ContactDone::Asked { key, facts } => self.asked(key, facts).await,
            ContactDone::Left {
                conversation,
                texts,
            } => self.left_read(conversation, texts).await,
            ContactDone::Named(lost) => self.lost_named(&lost),
        }
        self.mark_waiting();
    }

    /// A message from someone other than the owner, with a backend that takes contacts: an
    /// accepted contact's text in their direct conversation reaches the backend when the
    /// inbound policy lets them; anyone else is a stranger.
    pub(super) async fn contact_message(&mut self, message: Message) {
        let key = (message.sender_id, message.conversation_id);
        let waits = self.contacts.waiting.chats.contains_key(&key) || self.is_held(key);
        if !waits && let Some(direct) = self.placed(key, &message) {
            return self.decide(message, direct).await;
        }
        self.keep(message);
        self.drain(key).await;
        self.mark_waiting();
    }

    /// Lets `message` wait; it is lost when there is no room.
    fn keep(&mut self, message: Message) {
        let key = (message.sender_id, message.conversation_id);
        let message = self.lighten(message);
        let wanted = is_wanted(&message);
        if !self.contacts.waiting.keep(key, message) {
            tracing::warn!(event = "contact_text_no_room");
            self.save(|state| state.unhandled.lose(None, usize::from(wanted)));
        }
    }

    /// Notes where texts wait, for the next run if this one ends too soon.
    fn mark_waiting(&mut self) {
        let marks = self.contacts.waiting.marks();
        if marks != self.contacts.waiting.marked {
            self.save(|state| state.unhandled.waiting.clone_from(&marks));
            self.contacts.waiting.marked = marks;
        }
    }

    /// The backend works on a contact's text from now on.
    pub(super) fn contact_busy(&mut self, user: UserId) {
        self.contacts.waiting.busy.insert(user);
    }

    /// The backend asks a contact; a text that waits behind the one it works on answers.
    pub(super) async fn contact_request(&mut self, contact: &ContactId, request: BackendRequest) {
        self.open_contact_request(contact, request).await;
        for user in self.contacts.asked_users() {
            self.go_on(user).await;
        }
    }

    /// An edit or a delete reaches a text that waits. Any other event goes on.
    pub(super) fn on_other(&mut self, event: Event) {
        match event {
            Event::MessageEdited(message) | Event::MessageDeleted(message) => self.changed(message),
            other => self.on_audit(other),
        }
    }

    fn changed(&mut self, message: Message) {
        let key = (message.sender_id, message.conversation_id);
        let message = self.lighten(message);
        let waiting = &mut self.contacts.waiting;
        let Some(chat) = waiting.chats.get_mut(&key) else {
            return;
        };
        let id = message.client_msg_id;
        let Some(index) = chat.texts.iter().position(|kept| kept.client_msg_id == id) else {
            return;
        };
        chat.texts.remove(index);
        if message.deleted {
            return;
        }
        let has_room = waiting.has_room(key.0, &message);
        let chat = waiting.chats.entry(key).or_default();
        if has_room {
            chat.texts.insert(index, message);
        } else {
            chat.over += usize::from(is_wanted(&message));
        }
    }

    /// `message` with only what is needed of it: no text when it could not reach the
    /// backend anyway.
    fn lighten(&self, mut message: Message) -> Message {
        let sender = self.known_peer(message.sender_id);
        let unsure = self.inbound == push_sdk::InboundPolicy::OwnerAgents && sender.is_none();
        if message.kind != MessageKind::Text || !(unsure || self.inbound_allows(sender)) {
            message.body = None;
            message.attachments.clear();
        }
        for attachment in &mut message.attachments {
            attachment.thumbnail = Vec::new();
        }
        message
    }

    /// Something goes before the texts of a chat: older ones that are not read yet, or one
    /// the backend works on without having asked the sender anything.
    fn is_held(&self, (user, conversation): Key) -> bool {
        let waiting = &self.contacts.waiting;
        waiting.left.contains_key(&conversation)
            || (waiting.busy.contains(&user)
                && !self.contacts.asked_users().any(|asked| asked == user))
    }

    /// Whether `message` is in its sender's direct chat, once enough is known to decide on
    /// it; `None` until then. (`false` too when the sender or the message rules it out.)
    fn placed(&self, key: Key, message: &Message) -> Option<bool> {
        let (user, conversation) = key;
        let state = self.contacts.fresh_state(user)?.0;
        if state != ContactState::Accepted || message.kind != MessageKind::Text {
            return Some(false);
        }
        let chat = self.contacts.waiting.chats.get(&key);
        if chat.is_some_and(|chat| chat.elsewhere) {
            return Some(false);
        }
        let direct = *self.contacts.conversations.get(&user)? == conversation;
        if direct {
            self.fresh_peer(user)?;
        }
        Some(direct)
    }

    async fn go_on(&mut self, user: UserId) {
        for key in self.contacts.waiting.chats_of(user) {
            self.drain(key).await;
        }
    }

    /// Hands on the texts of a chat, oldest first, as far as that is possible now.
    async fn drain(&mut self, key: Key) {
        while let Some((message, direct)) = self.next_text(key) {
            // Before it goes on: no text is taken up twice.
            self.mark_waiting();
            self.decide(message, direct).await;
        }
        let held = self.is_held(key);
        let Some(chat) = self.contacts.waiting.chats.get(&key) else {
            return;
        };
        if chat.texts.is_empty() && !chat.asking {
            self.drained(key);
        } else if !chat.asking && !held {
            self.ask_about(key);
        }
    }

    fn next_text(&mut self, key: Key) -> Option<(Message, bool)> {
        if self.is_held(key) {
            return None;
        }
        let first = self.contacts.waiting.chats.get(&key)?.texts.front()?;
        let direct = self.placed(key, first)?;
        let chat = self.contacts.waiting.chats.get_mut(&key)?;
        Some((chat.texts.pop_front()?, direct))
    }

    /// Nothing of a chat waits any more: the texts that found no room are lost, if they
    /// could have reached the backend.
    fn drained(&mut self, (user, conversation): Key) {
        let chat = self.contacts.waiting.chats.remove(&(user, conversation));
        let over = chat.map_or(0, |chat| chat.over);
        let state = self.contacts.fresh_state(user).map(|(state, _)| state);
        let direct = self.contacts.conversations.get(&user) == Some(&conversation);
        if over > 0 && direct && state == Some(ContactState::Accepted) {
            self.save(|state| state.unhandled.lose(Some(user), over));
        }
    }

    fn ask_about(&mut self, key: Key) {
        let (user, conversation) = key;
        let known = self.contacts.conversations.get(&user);
        let facts = Facts {
            state: self.contacts.fresh_state(user),
            direct: known.map(|known| *known == conversation),
            peer: self.fresh_peer(user),
        };
        let fallback = self.known_peer(user).cloned();
        let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
            return;
        };
        chat.asking = true;
        let question = Question {
            key,
            has_text: chat.texts.iter().any(|kept| kept.kind == MessageKind::Text),
            needs_profile: self.inbound == push_sdk::InboundPolicy::OwnerAgents,
            fallback,
        };
        question.ask(facts, self.messenger.clone(), self.internal.clone());
    }

    async fn asked(&mut self, key: Key, facts: Option<Facts>) {
        let Some(chat) = self.contacts.waiting.chats.get_mut(&key) else {
            return;
        };
        chat.asking = false;
        let Some(facts) = facts else {
            return self.give_up(key);
        };
        chat.elsewhere = facts.direct == Some(false);
        let (user, conversation) = key;
        if facts.direct == Some(true) {
            self.contacts.conversations.insert(user, conversation);
        }
        if let Some(peer) = facts.peer {
            self.contacts.peers.insert(user, (peer, Instant::now()));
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
        let wanted = chat.texts.iter().filter(|message| is_wanted(message));
        let count = wanted.count() + chat.over;
        tracing::warn!(event = "contact_text_unplaced", count);
        self.save(|state| state.unhandled.lose(Some(key.0), count));
    }

    /// The user's profile as read lately (`None` inside: hidden).
    fn fresh_peer(&self, user: UserId) -> Option<Option<crate::messenger::Peer>> {
        let (peer, at) = self.contacts.peers.get(&user)?;
        (at.elapsed() < CONTACT_FRESH).then(|| peer.clone())
    }
}

#[cfg(test)]
mod tests;
