//! The agent's accepted contacts, for a backend that takes them
//! ([`crate::backend::Backend::accepts_contacts`]): their texts in their direct
//! conversation go to [`crate::backend::Backend::contact_prompt`] when the owner's inbound
//! policy lets them (see [`super::inbound`]), the backend's replies
//! and questions come back into that conversation, and only the contact who was asked
//! answers a question. Everything privileged stays the owner's: a contact may run only
//! `/help` and `/status`, and only the owner's calls are answered (the agent may call a
//! contact itself: [`super::contact_calls`]).

use push_sdk::{
    ActivityState, ClientMsgId, ContactState, ConversationId, Message, OpenCard, UserId,
};
use tokio::time::{Duration, Instant};

use super::placing::ContactDone;
use super::{Core, Internal};
use crate::backend::{
    Answer, BackendError, BackendRequest, ContactId, RequestKind, Responder, Taken,
};
use crate::cards::{self, CardKind, TypedOutcome};
use crate::commands::{self, Command};
use crate::messenger::{Messenger, Peer};
use crate::render::{formatted_bodies, reply_bodies};

/// How long the server's answer about a relationship (or a profile) is trusted.
pub(super) const CONTACT_FRESH: Duration = Duration::from_secs(60);
/// A contact's `/help`.
pub const CONTACT_HELP: &str = "\
/status: the agent's name and version
/help: this list
Anything else goes to the agent.";
/// The notice every contact sees once per session and in `/help`, when the owner's name
/// is not known (spec 2026-11-06 agent connections §7).
pub const NOTICE: &str = "Chats with this agent are visible to its owner.";

/// "Chats with <agent> are visible to its owner, <owner> (@<handle>)."
pub fn notice(agent: Option<&str>, owner: Option<(String, String)>) -> String {
    match (agent, owner) {
        (Some(agent), Some((owner, handle))) => {
            format!("Chats with {agent} are visible to its owner, {owner} (@{handle}).")
        }
        (None, Some((owner, handle))) => {
            format!("Chats with this agent are visible to its owner, {owner} (@{handle}).")
        }
        (Some(agent), None) => format!("Chats with {agent} are visible to its owner."),
        (None, None) => NOTICE.to_owned(),
    }
}

/// A contact's command other than `/help` and `/status`.
pub const OWNER_ONLY: &str = "Only the agent's owner can use this command.";

/// Where the agent's exchange with a contact is posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ContactChat {
    /// Their direct chat with the agent.
    Direct(ConversationId),
    /// They have no direct chat with the agent (one the agent called; opening a chat is
    /// a gated action of its own): the owner's chat, each post labelled with `handle`.
    Owner { handle: String },
}

impl ContactChat {
    pub(super) fn direct(&self) -> Option<ConversationId> {
        match self {
            Self::Direct(conversation) => Some(*conversation),
            Self::Owner { .. } => None,
        }
    }
}

/// The title of a contact's words posted in the owner's chat: "📞 @bob 🎤 voice".
fn heard_title(handle: &str, title: &str) -> String {
    format!("📞 @{handle} {title}")
}

/// The title of the agent's words to a contact posted in the owner's chat.
fn told_title(handle: &str) -> String {
    format!("📞 to @{handle}")
}

/// A contact's open question.
pub(super) struct ContactRequest {
    /// Who was asked: the only one whose answer counts.
    user: UserId,
    conversation: ConversationId,
    kind: CardKind,
    responder: Option<Responder>,
    /// The card; `None` for a question shown as text only.
    card: Option<ClientMsgId>,
    deadline: Instant,
}

/// What the core knows about the agent's contacts.
pub(super) struct Contacts {
    /// Each user's relationship and when it was learned.
    states: std::collections::HashMap<UserId, (ContactState, Instant)>,
    /// Each user's profile (`None` when hidden) and when it was read.
    pub(super) peers: std::collections::HashMap<UserId, (Option<Peer>, Instant)>,
    /// Each contact's direct conversation with the agent.
    pub(super) conversations: std::collections::HashMap<UserId, ConversationId>,
    /// Their texts that wait (see [`super::placing`]).
    pub(super) waiting: super::placing::Waiting,
    /// The contacts' open questions, oldest first.
    pub(super) open: Vec<ContactRequest>,
    /// The activity shown in each contact's conversation (not idle), and when it was sent.
    activity: std::collections::HashMap<ConversationId, (ActivityState, Option<String>, Instant)>,
    /// That chats are visible to the owner, with the owner's name.
    pub(super) notice: String,
    /// The contacts told the notice in this session.
    pub(super) noticed: std::collections::HashSet<UserId>,
}

impl Default for Contacts {
    fn default() -> Self {
        Self {
            states: std::collections::HashMap::new(),
            peers: std::collections::HashMap::new(),
            conversations: std::collections::HashMap::new(),
            waiting: super::placing::Waiting::default(),
            open: Vec::new(),
            activity: std::collections::HashMap::new(),
            notice: NOTICE.to_owned(),
            noticed: std::collections::HashSet::new(),
        }
    }
}

impl Contacts {
    /// The server's word on `user`, and when it was learned; `None` when it is out of date.
    pub(super) fn fresh_state(&self, user: UserId) -> Option<(ContactState, Instant)> {
        let known = self.states.get(&user).copied();
        known.filter(|(_, at)| at.elapsed() < CONTACT_FRESH)
    }

    /// The relationship as asked at `at`, unless a later word came meanwhile.
    pub(super) fn learn_state(&mut self, user: UserId, state: ContactState, at: Instant) {
        let known = self.states.entry(user).or_insert((state, at));
        if known.1 <= at {
            *known = (state, at);
        }
    }
}

impl<M: Messenger> Core<M> {
    /// Handles a message once what must be known about it is ([`super::placing`]); `direct`:
    /// it is in its sender's direct chat.
    pub(super) async fn decide(&mut self, message: Message, direct: bool) {
        let (user, conversation) = (message.sender_id, message.conversation_id);
        let state = self.contacts.states.get(&user).map(|(state, _)| *state);
        if state != Some(ContactState::Accepted) {
            return self.stranger(user, conversation);
        }
        if !direct {
            tracing::debug!(event = "contact_message_ignored", kind = ?message.kind);
            return;
        }
        if self.before_start(&message) {
            tracing::info!(event = "old_text_skipped");
            return;
        }
        self.direct_text(message).await;
    }

    /// A text of an accepted contact in their direct chat: the loop guard and the inbound
    /// policy decide on it.
    async fn direct_text(&mut self, message: Message) {
        let (user, conversation) = (message.sender_id, message.conversation_id);
        let peer = self.known_peer(user).cloned();
        if let Some(agent) = peer.as_ref().filter(|peer| peer.agent) {
            self.agent_turn(conversation, &agent.handle);
            if self.loop_paused(conversation) {
                tracing::debug!(event = "loop_guard_ignored");
                return;
            }
        }
        if !self.inbound_allows(peer.as_ref()) {
            tracing::info!(
                event = "contact_not_allowed",
                policy = self.intake.messages.as_str()
            );
            return self.stranger(user, conversation);
        }
        let agent = peer.is_some_and(|peer| peer.agent);
        if message.attachments.iter().any(crate::files::is_file) {
            return self.contact_files(message, agent).await;
        }
        if let Some(text) = message.body {
            // A contact's images never reach the backend: it reads them as a marker.
            let text = crate::images::with_marker(text, message.attachments.len());
            self.contact_text(user, conversation, text, agent).await;
        } else if message.attachments.is_empty() {
            // It waited too long, or while the policy still kept its sender out.
            self.contacts.waiting.lose(user, 1);
        }
    }

    /// The user is an accepted contact as far as the bridge knows, or it does not know.
    pub(super) fn may_be_contact(&self, user: UserId) -> bool {
        let known = self.contacts.states.get(&user);
        known.is_none_or(|(state, _)| *state == ContactState::Accepted)
    }

    /// A relationship changed: what the server said is the latest word.
    pub(super) fn contact_changed(&mut self, user: UserId, state: ContactState) {
        if state == ContactState::RequestedIn {
            // The owner decides on requests to an agent (the server answers the agent
            // OWNER_DECIDES): nothing to do here but note it.
            tracing::info!(event = "contact_request_waiting");
        }
        self.contacts.states.insert(user, (state, Instant::now()));
    }

    /// The direct chat with `user` if there is one. Never opens one: that is a gated
    /// action of the agent's own (`send_message`).
    pub(super) async fn known_direct(&mut self, user: UserId) -> Option<ConversationId> {
        if let Some(conversation) = self.contacts.conversations.get(&user) {
            return Some(*conversation);
        }
        match self.messenger.existing_direct(user).await {
            Ok(found) => {
                if let Some(conversation) = found {
                    self.contacts.conversations.insert(user, conversation);
                }
                found
            }
            Err(error) => {
                tracing::warn!(event = "contact_conversation_failed", code = error.code());
                None
            }
        }
    }

    /// A contact's text: `/help` and `/status` run, other commands are the owner's; with
    /// a question open the text answers it; else it goes to the backend. People (not
    /// `agent`s) are told once that the owner reads along.
    pub(super) async fn contact_text(
        &mut self,
        user: UserId,
        conversation: ConversationId,
        text: String,
        agent: bool,
    ) {
        if !agent && self.contacts.noticed.insert(user) {
            let notice = self.contacts.notice.clone();
            self.contact_reply(conversation, &notice);
        }
        let text = match commands::parse(&text) {
            None | Some(Command::Passthrough(_)) => text,
            Some(command) => {
                tracing::info!(event = "contact_command", name = command.name());
                let reply = match command {
                    Command::Help => format!("{CONTACT_HELP}\n\n{}", self.contacts.notice),
                    Command::Status => self.contact_status().await,
                    _ => OWNER_ONLY.to_owned(),
                };
                return self.contact_reply(conversation, &reply);
            }
        };
        if let Some(index) = self
            .contacts
            .open
            .iter()
            .position(|request| request.user == user)
        {
            match cards::answer_from_text(&self.contacts.open[index].kind, &text) {
                TypedOutcome::Answer(answer) => {
                    let request = self.contacts.open.remove(index);
                    tracing::info!(event = "contact_card_answered_by_text");
                    self.settle_contact(request, answer).await;
                }
                TypedOutcome::Retry(reply) => self.contact_reply(conversation, reply),
            }
            return;
        }
        tracing::info!(event = "contact_prompt");
        let taken = self.next_waits_until_taken(user);
        self.prompt_contact(user, ContactChat::Direct(conversation), text, taken)
            .await;
    }

    /// Gives a contact's `text` to the backend as their message, showing the agent at
    /// work in their chat meanwhile.
    pub(super) async fn prompt_contact(
        &mut self,
        user: UserId,
        chat: ContactChat,
        text: String,
        taken: Taken,
    ) {
        if !self.lets_contact_through(user) {
            return;
        }
        if let Some(conversation) = chat.direct() {
            let working = self.labels.working.clone();
            self.contact_activity(conversation, ActivityState::Working, Some(&working))
                .await;
        }
        let info = self.contact_info(user, &chat).await;
        self.trail_contact_started(&chat);
        let backend = self.backend.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = backend
                .contact_prompt(ContactId(user.to_string()), info, &text, taken)
                .await;
            let _ = internal.send(Internal::Contact(ContactDone::Prompted { chat, result }));
        });
    }

    /// `/status` for a contact: the backend's name and version, nothing about the
    /// owner's session or folders.
    async fn contact_status(&self) -> String {
        let status = self.backend.status().await;
        let version = status.ok().and_then(|status| status.version);
        let version = version.or_else(|| self.version.clone());
        format!("{}: {}", self.name, version.as_deref().unwrap_or("unknown"))
    }

    /// The backend is done with a contact's text.
    pub(super) async fn contact_prompted(
        &mut self,
        chat: ContactChat,
        result: Result<(), BackendError>,
    ) {
        self.trail_contact_ended(&chat, result.as_ref().err());
        self.approvals.contact_prompted(self.turn.is_some());
        if let Err(error) = result {
            tracing::warn!(
                event = "contact_prompt_failed",
                method = error.method.as_str(),
                code = error.code.as_str()
            );
            self.contact_post(&chat, &error.to_string());
        }
        let Some(conversation) = chat.direct() else {
            return;
        };
        if !self.contact_waiting(conversation) {
            self.contact_activity(conversation, ActivityState::Idle, None)
                .await;
        }
    }

    /// The contact the backend names, with where to post to them: their direct chat, or
    /// for the contact on a call the agent placed, the call's chat.
    fn contact_of(&self, contact: &ContactId) -> Option<(UserId, ContactChat)> {
        if let Some((user, conversation)) = self
            .contacts
            .conversations
            .iter()
            .find(|(user, _)| user.to_string() == contact.0)
        {
            return Some((*user, ContactChat::Direct(*conversation)));
        }
        match self.call.as_ref().and_then(|call| call.purpose.as_ref()) {
            Some(super::calling::Purpose::Contact { peer, chat, .. })
                if peer.to_string() == contact.0 =>
            {
                Some((*peer, chat.clone()))
            }
            _ => None,
        }
    }

    /// The backend's reply to a contact: plain text to an agent (a turn for its
    /// backend), formatted as its turns are to a person.
    pub(super) fn contact_backend_reply(&mut self, contact: &ContactId, text: &str) {
        let Some((user, chat)) = self.contact_of(contact) else {
            tracing::warn!(event = "contact_unknown");
            return;
        };
        self.speak_to_contact(user, text);
        let conversation = match chat {
            ContactChat::Direct(conversation) => conversation,
            ContactChat::Owner { handle } => {
                for body in formatted_bodies(Some(&told_title(&handle)), text, self.format) {
                    self.send_to(self.conversation, &body);
                }
                return;
            }
        };
        if self.is_agent(user) {
            if self.loop_paused(conversation) {
                tracing::info!(event = "loop_guard_reply_dropped");
                return;
            }
            match self.messenger.send_text(conversation, text) {
                Ok(_) => {
                    let handle = self
                        .known_peer(user)
                        .map(|peer| peer.handle.clone())
                        .unwrap_or_default();
                    self.agent_turn(conversation, &handle);
                }
                Err(error) => tracing::warn!(event = "send_failed", code = error.code()),
            }
            return;
        }
        for body in formatted_bodies(None, text, self.format) {
            self.send_to(conversation, &body);
        }
    }

    /// The backend asks a contact: a question card in their conversation that only they
    /// may answer. Anything but a question is declined.
    pub(super) async fn open_contact_request(
        &mut self,
        contact: &ContactId,
        request: BackendRequest,
    ) {
        let BackendRequest { kind, responder } = request;
        let Some((user, chat)) = self.contact_of(contact) else {
            tracing::warn!(event = "contact_unknown");
            return responder.answer(Answer::Decline);
        };
        // Without a chat of their own, the contact cannot answer a card.
        let Some(conversation) = chat.direct() else {
            tracing::info!(event = "contact_request_refused", kind = "no_chat");
            return responder.answer(Answer::Decline);
        };
        let RequestKind::Question {
            question,
            options,
            multi_select,
            allow_free_text,
        } = &kind
        else {
            tracing::warn!(event = "contact_request_refused", kind = ?kind);
            return responder.answer(Answer::Decline);
        };
        let plan = cards::question_card(question, options, *multi_select, *allow_free_text);
        tracing::info!(event = "contact_request_opened", kind = ?plan.kind);
        let card = match &plan.card {
            Some(body) => match self.messenger.send_rich(conversation, body) {
                Ok(id) => Some(id),
                Err(error) => {
                    tracing::warn!(event = "card_refused", code = error.code());
                    responder.answer(Answer::Decline);
                    return self.contact_reply(
                        conversation,
                        &format!(
                            "Could not show the card ({}); the request was declined.",
                            error.code()
                        ),
                    );
                }
            },
            None => None,
        };
        for body in &plan.follow_ups {
            self.send_to(conversation, body);
        }
        if let Some(id) = card {
            let timeout_ms = i64::try_from(self.answer_timeout.as_millis()).unwrap_or(i64::MAX);
            self.cards.open(OpenCard {
                conversation,
                client_msg_id: id,
                message_id: None,
                owner: user,
                offered: plan.offered.clone(),
                max_values: plan.max_values,
                deadline_ms: self.clock.now_ms().saturating_add(timeout_ms),
            });
        }
        self.contacts.open.push(ContactRequest {
            user,
            conversation,
            kind: plan.kind,
            responder: Some(responder),
            card,
            deadline: Instant::now() + self.answer_timeout,
        });
        let label = self.labels.question.clone();
        self.contact_activity(conversation, ActivityState::Waiting, Some(&label))
            .await;
    }

    /// A card answer the CardBook accepted (from the one who was asked) for a contact's
    /// card; `false` when `card` is not one.
    pub(super) async fn contact_card_answered(
        &mut self,
        card: ClientMsgId,
        values: &[String],
    ) -> bool {
        let Some(index) = self
            .contacts
            .open
            .iter()
            .position(|request| request.card == Some(card))
        else {
            return false;
        };
        let request = self.contacts.open.remove(index);
        let answer = cards::answer_from_values(&request.kind, values);
        tracing::info!(event = "contact_card_answered", values = values.len());
        self.settle_contact(request, answer).await;
        true
    }

    async fn settle_contact(&mut self, request: ContactRequest, answer: Answer) {
        if let Some(card) = request.card {
            self.cards.close(card);
        }
        let answer = self.contact_answer(request.user, answer);
        if let Some(responder) = request.responder {
            responder.answer(answer);
        }
        let working = self.labels.working.clone();
        self.contact_activity(request.conversation, ActivityState::Working, Some(&working))
            .await;
    }

    /// The server refused a contact's card: its request is declined. `false` when `id`
    /// is not a contact's card.
    pub(super) fn contact_card_refused(&mut self, id: ClientMsgId, code: &str) -> bool {
        let Some(index) = self
            .contacts
            .open
            .iter()
            .position(|request| request.card == Some(id))
        else {
            return false;
        };
        let request = self.contacts.open.remove(index);
        self.cards.close(id);
        if let Some(responder) = request.responder {
            responder.answer(Answer::Decline);
        }
        if code != "not_contact" {
            self.contact_reply(
                request.conversation,
                &format!("Could not show the card ({code}); the request was declined."),
            );
        }
        true
    }

    /// Contacts' questions past their deadline get their timeout answer and "No answer;
    /// skipped".
    pub(super) fn expire_contact_requests(&mut self) {
        let now = Instant::now();
        let (expired, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.contacts.open)
            .into_iter()
            .partition(|request| request.deadline <= now);
        self.contacts.open = open;
        for request in expired {
            tracing::info!(event = "contact_card_expired");
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            if let (Some(responder), Some(answer)) =
                (request.responder, cards::timeout_answer(&request.kind))
            {
                responder.answer(answer);
            }
            self.contact_reply(request.conversation, "No answer; skipped");
        }
    }

    /// The bridge stops: the contacts' questions are declined, said once per
    /// conversation, and their activity goes idle.
    pub(super) async fn close_contact_requests(&mut self) {
        self.note_unhandled();
        let open = std::mem::take(&mut self.contacts.open);
        let mut told: Vec<ConversationId> = Vec::new();
        for request in open {
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            if !told.contains(&request.conversation) {
                told.push(request.conversation);
                self.contact_reply(request.conversation, "Declined: the bridge was stopped.");
            }
        }
        for conversation in told {
            self.contact_activity(conversation, ActivityState::Idle, None)
                .await;
        }
    }

    /// A contact's question is open in `conversation`.
    fn contact_waiting(&self, conversation: ConversationId) -> bool {
        self.contacts
            .open
            .iter()
            .any(|request| request.conversation == conversation)
    }

    /// The bridge's own words to a contact (`agent.reply@1`, masked).
    pub(super) fn contact_reply(&self, conversation: ConversationId, text: &str) {
        for body in reply_bodies(None, text) {
            self.send_to(conversation, &body);
        }
    }

    /// The bridge's own words to a contact in `chat`: in the owner's chat, labelled.
    pub(super) fn contact_post(&self, chat: &ContactChat, text: &str) {
        match chat {
            ContactChat::Direct(conversation) => self.contact_reply(*conversation, text),
            ContactChat::Owner { handle } => {
                for body in reply_bodies(Some(&told_title(handle)), text) {
                    self.send_to(self.conversation, &body);
                }
            }
        }
    }

    /// What a contact said (titled `title`), posted in `chat`: in the owner's chat,
    /// labelled with their handle.
    pub(super) fn contact_heard(&self, chat: &ContactChat, title: &str, text: &str) {
        let (conversation, title) = match chat {
            ContactChat::Direct(conversation) => (*conversation, title.to_owned()),
            ContactChat::Owner { handle } => (self.conversation, heard_title(handle, title)),
        };
        for body in reply_bodies(Some(&title), text) {
            self.send_to(conversation, &body);
        }
    }

    fn send_to(&self, conversation: ConversationId, body: &str) {
        if let Err(error) = self.messenger.send_rich(conversation, body) {
            tracing::warn!(event = "send_failed", code = error.code());
        }
    }

    async fn contact_activity(
        &mut self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) {
        if state == ActivityState::Idle {
            self.contacts.activity.remove(&conversation);
        } else {
            self.contacts.activity.insert(
                conversation,
                (state, label.map(str::to_owned), Instant::now()),
            );
        }
        if let Err(error) = self.messenger.activity(conversation, state, label).await {
            tracing::debug!(event = "activity_failed", code = error.code());
        }
    }

    /// Sends the contacts' lasting activity again when due (others show it for 30 s), or
    /// at once with `force` (after a reconnect).
    pub(super) async fn refresh_contact_activity(&mut self, force: bool) {
        let now = Instant::now();
        let due: Vec<_> = self
            .contacts
            .activity
            .iter()
            .filter(|(_, (_, _, sent))| {
                force || now.saturating_duration_since(*sent) >= super::ACTIVITY_REFRESH
            })
            .map(|(conversation, (state, label, _))| (*conversation, *state, label.clone()))
            .collect();
        for (conversation, state, label) in due {
            self.contact_activity(conversation, state, label.as_deref())
                .await;
        }
    }
}
