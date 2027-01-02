//! Texts between the sessions of one owner (docs/agent-bridge.md, "A session in another
//! program"). The bridge delivers and the program decides. When a text cannot be delivered, or
//! its owner has to decide, the session that sent it hears so.

use std::collections::HashMap;
use std::time::Duration;

use push_sdk::{ClientMsgId, ConversationId, Message, SdkError, UserId};
use serde_json::{Map, json};
use tokio::time::Instant;

use crate::backend::{ContactInfo, Delivery, WindowNews};
use crate::commands::{self, Command};
use crate::core::Core;
use crate::core::agent_sends::{Kind, SentTo};
use crate::core::contacts::{CONTACT_FRESH, ContactChat};
use crate::messenger::{Messenger, Peer, param, template};
use crate::render::rich_body;
use crate::session_name::session_name;

/// The card between two sessions that says what became of a text. An older bridge ignores it.
const CARD: &str = "agent.delivery@1";

/// A contact's text for the backend.
pub(in crate::core) struct ContactText {
    pub(in crate::core) text: String,
    /// `None` for what was said on a call.
    pub(in crate::core) origin: Option<Origin>,
}

/// Where a contact's text comes from, as the server says when the program is to get it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::core) struct Origin {
    pub(in crate::core) text: ClientMsgId,
    pub(in crate::core) seq: Option<i64>,
    /// When the server stored it.
    sent_us: Option<i64>,
    /// It counts as one of the owner's other sessions (see [`Core::counts_as_session`]).
    pub(in crate::core) is_session: bool,
    /// What the session said about itself with the text. Who says it also reads what became of it.
    pub(in crate::core) approvals_off: Option<bool>,
}

impl From<String> for ContactText {
    fn from(text: String) -> Self {
        Self { text, origin: None }
    }
}

/// The owner reads at most one line in this time about texts of one session that were not
/// delivered. The others are counted with the lost texts.
const LINE_EVERY: Duration = Duration::from_secs(60);
/// How long a profile says whether a session counts as one. Its computer may be disconnected at
/// any time.
const SESSION_FRESH: Duration = Duration::from_secs(2);

/// What this session knows about its talk with the owner's other sessions.
#[derive(Default)]
pub(in crate::core) struct SessionTalk {
    /// When the owner read a line about a session.
    lines: HashMap<UserId, Instant>,
    /// The last message to each agent.
    last: HashMap<ConversationId, ClientMsgId>,
}

impl<M: Messenger> Core<M> {
    /// The session of the same owner whose agent `user` is, for a session in another program.
    pub(in crate::core) fn session_peer(&self, user: UserId) -> Option<&Peer> {
        let peer = self.known_peer(user)?;
        let is_session = peer.is_session && self.is_own_agent(peer);
        (is_session && self.backend.is_attached()).then_some(peer)
    }

    /// Where `message` comes from. The profile of its sender was read just now.
    pub(in crate::core) fn origin_of(&self, message: &Message) -> Origin {
        Origin {
            text: message.client_msg_id,
            seq: message.seq,
            sent_us: message.server_ts,
            is_session: self.counts_as_session(message.sender_id, message.server_ts),
            approvals_off: message.approvals_off,
        }
    }

    /// `origin` as it is now, after the files of the text took their time to arrive.
    pub(in crate::core) async fn origin_now(&mut self, user: UserId, origin: Origin) -> Origin {
        if self.backend.is_attached() {
            self.peer(user).await;
        }
        Origin {
            is_session: self.counts_as_session(user, origin.sent_us),
            ..origin
        }
    }

    /// The text at `seq` of `chat` waited for a decision, and the server does not say now what its
    /// sender is. So nobody can decide on it, and it stays noted for the next start.
    pub(in crate::core) fn is_left_undecided(
        &self,
        user: UserId,
        (chat, seq): (ConversationId, Option<i64>),
    ) -> bool {
        let is_left = self.contacts.waiting.undecided.has(chat, seq) && !self.is_peer_fresh(user);
        if is_left {
            tracing::warn!(event = "undecided_texts_left", count = 1);
        }
        is_left
    }

    /// A session counts as one only while its computer is connected, and only for what it sent
    /// since then: a computer that its owner disconnected gets no trust for its last texts. An
    /// old profile says nothing about that.
    fn counts_as_session(&self, user: UserId, sent_us: Option<i64>) -> bool {
        let since = self
            .session_peer(user)
            .and_then(|peer| peer.connected_since_ms);
        let is_after = |since: i64| sent_us.is_some_and(|sent| sent / 1000 > since);
        since.is_some_and(is_after) && self.is_peer_fresh(user)
    }

    /// The profile of `user` was read lately enough to decide on a text now.
    pub(in crate::core) fn is_peer_fresh(&self, user: UserId) -> bool {
        let known = self.contacts.peers.get(&user);
        known.is_some_and(|(peer, at)| {
            at.elapsed() < fresh_for(peer.as_ref(), self.owner_of_sessions())
        })
    }

    /// The owner, for a session in another program: the owner's other agents may be sessions.
    pub(in crate::core) fn owner_of_sessions(&self) -> Option<UserId> {
        self.backend.is_attached().then_some(self.owner)
    }

    /// The program decides itself about the text.
    pub(in crate::core) fn leaves_it_to_the_program(&self, origin: Option<Origin>) -> bool {
        self.backend.gates_sessions() && origin.is_some_and(|origin| origin.is_session)
    }

    /// The command in `text`, if the bridge is to answer it.
    pub(in crate::core) fn command_of(
        &self,
        text: &str,
        origin: Option<Origin>,
    ) -> Option<Command> {
        commands::parse(text).filter(|_| !self.leaves_it_to_the_program(origin))
    }

    /// A text of `user` was not delivered, because approvals are off. For another session this
    /// is seen at once: in this chat, in this program and in the program of that session.
    pub(in crate::core) fn text_held_back(
        &mut self,
        user: UserId,
        chat: &ContactChat,
        origin: Option<Origin>,
    ) {
        let Some(peer) = self.session_peer(user).cloned() else {
            self.contacts.waiting.lose(user, 1);
            return self.tell_held_back(user, chat);
        };
        self.backend.tell_window(WindowNews::Refused(named(&peer)));
        self.show_held_back(&peer);
        let reads_cards = |origin: &Origin| origin.approvals_off.is_some();
        match (chat.direct(), origin.filter(reads_cards)) {
            (Some(chat), Some(origin)) => {
                let mark = origin.seq.map(|seq| (chat, seq));
                if !mark.is_some_and(|mark| self.waiting_text_held_back(mark)) {
                    self.send_state(chat, origin.text, Delivery::ApprovalsOff);
                }
            }
            // An older bridge reads only a text.
            _ => self.tell_held_back(user, chat),
        }
    }

    fn show_held_back(&mut self, peer: &Peer) {
        let lines = &mut self.contacts.talk.lines;
        let last = lines.get(&peer.user_id);
        if last.is_some_and(|at| at.elapsed() < LINE_EVERY) {
            return self.contacts.waiting.lose(peer.user_id, 1);
        }
        lines.insert(peer.user_id, Instant::now());
        let title = title_of(peer).map(|title| format!(" \"{title}\""));
        self.reply(&format!(
            "A message of @{}{} was not delivered: approvals are off here.",
            peer.handle,
            title.unwrap_or_default()
        ));
    }

    /// Tells another session what became of its `text`. A card starts no work in any bridge, so
    /// two sessions cannot go on about it. The card, if it is on its way.
    pub(super) fn send_state(
        &self,
        chat: ConversationId,
        text: ClientMsgId,
        state: Delivery,
    ) -> Option<ClientMsgId> {
        let mut params = Map::new();
        params.insert("state".to_owned(), json!(state.as_str()));
        params.insert("text".to_owned(), json!(state.words()));
        params.insert("message".to_owned(), json!(text.to_string()));
        let body = rich_body(CARD, params, state.words());
        let sent = self.messenger.send_rich(chat, &body);
        let failed = |error: &SdkError| tracing::warn!(event = "send_failed", code = error.code());
        sent.inspect_err(failed).ok()
    }

    /// A card from an agent that is a contact: it never prompts the backend. The program hears
    /// what it says about the last message to another session.
    pub(in crate::core) async fn contact_card(&mut self, message: Message) {
        let body = message.body.as_deref().unwrap_or_default();
        let is_read = self.backend.is_attached() && template(body) == CARD;
        let state = param(body, "state").and_then(|state| Delivery::parse(&state));
        let Some(state) = state.filter(|_| is_read) else {
            return tracing::debug!(event = "contact_reply_ignored");
        };
        self.peer(message.sender_id).await;
        let Some(to) = self.session_peer(message.sender_id).map(named) else {
            return tracing::info!(event = "session_state_refused");
        };
        let last = self.contacts.talk.last.get(&message.conversation_id);
        let is_about = |last: &ClientMsgId| param(body, "message") == Some(last.to_string());
        if last.is_none_or(is_about) {
            self.backend.tell_window(WindowNews::Delivery { to, state });
        }
        let seqs: Vec<i64> = message.seq.into_iter().collect();
        self.read(message.conversation_id, &seqs);
    }

    /// `ids` are on their way to `to`.
    pub(in crate::core) fn note_last(&mut self, to: &SentTo, ids: &[ClientMsgId]) {
        if let Some(id) = ids.last()
            && to.kind == Kind::Agent
            && self.backend.is_attached()
        {
            self.contacts.talk.last.insert(to.conversation, *id);
            // One that is not known counts as a session: that only costs a wait.
            if self.contacts.handles.may_be_session(&to.handle) {
                self.work.hand_over();
            }
        }
    }

    /// Each message to another agent says whether approvals are off now. That is a claim of
    /// trust, so a mode that the bridge does not know counts as on here, and as off for what
    /// comes in.
    pub(in crate::core) fn state_approvals(&self) {
        if self.backend.is_attached() {
            let is_first_known = self.backend.is_mode_known();
            let are_off = self.approvals.are_known_off(is_first_known);
            self.messenger.state_approvals(are_off);
        }
    }
}

/// How long the profile `peer` is good to decide on a text. For an agent of the `owner` of
/// sessions that is short: it may be a session.
pub(in crate::core) fn fresh_for(peer: Option<&Peer>, owner: Option<UserId>) -> Duration {
    let may_be_session = |peer: &Peer| peer.agent && owner.is_some() && peer.owner == owner;
    if peer.is_some_and(may_be_session) {
        SESSION_FRESH
    } else {
        CONTACT_FRESH
    }
}

/// Another session, by its handle and its name.
fn named(peer: &Peer) -> ContactInfo {
    ContactInfo {
        handle: Some(peer.handle.clone()),
        title: title_of(peer),
        ..ContactInfo::default()
    }
}

/// The name of `peer` on one line; `None` when it has none.
pub(in crate::core) fn title_of(peer: &Peer) -> Option<String> {
    Some(session_name(&peer.name)).filter(|name| !name.is_empty())
}

#[cfg(test)]
pub(in crate::core) mod tests;
