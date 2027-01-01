//! What a [`TestMessenger`] answers when the core asks about a contact.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use push_sdk::{
    ClientMsgId, ContactState, ConversationId, Event, Message, MessageKind, SdkError, UserId,
};

use super::{Messenger, Peer, Range, TestMessenger};

/// The next answers, in order; without one, what the test set up is the answer.
#[derive(Default)]
pub(super) struct Script {
    kinds: VecDeque<Result<Option<bool>, SdkError>>,
    relationships: VecDeque<Result<ContactState, SdkError>>,
    profiles: VecDeque<SdkError>,
    /// What the server has.
    history: Vec<Message>,
    /// The next device gets this error for its first read of the history.
    history_error: Option<SdkError>,
    is_history_failing: bool,
    /// The chat that the server does not give, and how often.
    refused: Option<(ConversationId, usize)>,
    /// How long each answer takes.
    delay: Duration,
    /// Chats the server has and this device does not know yet.
    unstored: HashSet<ConversationId>,
    /// The server's word on each send, while a test holds it back.
    outcomes: Option<VecDeque<Event>>,
    /// How long the client takes to say that a file or an image is queued.
    queueing: Duration,
}

impl Script {
    /// What is the same for each device.
    pub(super) fn on_the_server(&self) -> Self {
        Self {
            history: self.history.clone(),
            history_error: self.history_error.clone(),
            is_history_failing: true,
            ..Self::default()
        }
    }
}

impl TestMessenger {
    /// The next question for a conversation's kind gets `answer`.
    pub fn next_kind(&self, answer: Result<Option<bool>, SdkError>) {
        self.lock().script.kinds.push_back(answer);
    }

    /// The next question for a relationship gets `answer`.
    pub fn next_relationship(&self, answer: Result<ContactState, SdkError>) {
        self.lock().script.relationships.push_back(answer);
    }

    /// The next question for profiles fails with `error`.
    pub fn fail_next_profile(&self, error: SdkError) {
        self.lock().script.profiles.push_back(error);
    }

    /// From now on each answer about a contact takes `delay`.
    pub fn delay_answers(&self, delay: Duration) {
        self.lock().script.delay = delay;
    }

    /// The server has `message`; no event tells of it.
    pub fn keep_in_history(&self, message: Message) {
        self.lock().script.history.push(message);
    }

    /// The server has the card or reply `id` that the agent sent.
    pub fn keep_own_in_history(&self, id: ClientMsgId, body: &str) {
        let seq = self.stored_seq(id).expect("it was sent");
        let conversation = self.conversation();
        let mut message = self.message(conversation, self.me(), MessageKind::Rich, body);
        message.client_msg_id = id;
        message.seq = Some(seq);
        self.keep_in_history(message);
    }

    /// The next reads of the history fail for good, one for each `error`.
    pub fn fail_history(&self, conversation: ConversationId, times: usize) {
        self.lock().script.refused = Some((conversation, times));
    }

    /// The first read of the history fails for the next device.
    pub fn fail_history_of_next_device(&self) {
        self.lock().script.history_error = Some(SdkError::Invalid("no".to_owned()));
    }

    /// The server has `message` in the place of the one with the same id.
    pub fn change_in_history(&self, message: Message) {
        let mut recorded = self.lock();
        let mut history = recorded.script.history.iter_mut();
        let id = message.client_msg_id;
        let kept = history.find(|kept| kept.client_msg_id == id);
        *kept.expect("it was kept") = message;
    }

    /// The owner approved the agent's chat with `peer`: the server opens it. As the real
    /// client, this device takes no message for it until it asked for the chat itself.
    pub fn approve_chat(&self, peer: UserId) -> ConversationId {
        let conversation = self.conversation_with(peer);
        self.lock().script.unstored.insert(conversation);
        conversation
    }

    /// The direct chat with `peer` as the server answers `OpenDirect`, known from now on.
    pub(super) fn opened_direct(&self, peer: UserId) -> ConversationId {
        let conversation = self.conversation_with(peer);
        self.lock().script.unstored.remove(&conversation);
        conversation
    }

    /// The id of a new message in `conversation`, if this device knows the chat.
    pub(super) fn new_message(
        &self,
        conversation: ConversationId,
    ) -> Result<ClientMsgId, SdkError> {
        if self.lock().script.unstored.contains(&conversation) {
            return Err(SdkError::Invalid("no such conversation".to_owned()));
        }
        Ok(ClientMsgId::new())
    }

    /// From now on the server's word on a send comes when the test releases it.
    pub fn hold_outcomes(&self) {
        self.lock().script.outcomes = Some(VecDeque::new());
    }

    /// The client signs in again, as another device. As in the SDK, what waits for the server
    /// waits on: only another user empties the outbox.
    pub fn sign_in_again(&self) {
        for state in [
            push_sdk::ConnectionState::Connecting,
            push_sdk::ConnectionState::Connected,
        ] {
            self.inject(Event::ConnectionStateChanged(state));
        }
    }

    /// From now on a file or an image is queued `delay` before the core hears of it.
    pub fn delay_queueing(&self, delay: Duration) {
        self.lock().script.queueing = delay;
    }

    pub(super) async fn tell_queued(&self, id: ClientMsgId) -> Result<ClientMsgId, SdkError> {
        let delay = self.lock().script.queueing;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        Ok(id)
    }

    /// The oldest outcome held back reaches the core.
    pub fn release_outcome(&self) {
        let mut recorded = self.lock();
        let held = recorded.script.outcomes.as_mut();
        let event = held.and_then(VecDeque::pop_front).expect("an outcome");
        drop(recorded);
        self.inject(event);
    }

    /// Every outcome held back reaches the core.
    pub fn release_outcomes(&self) {
        let held = self.lock().script.outcomes.replace(VecDeque::new());
        held.into_iter()
            .flatten()
            .for_each(|event| self.inject(event));
    }

    /// The newest outcome held back becomes a refusal with `error`.
    pub fn refuse_last(&self, error: SdkError) {
        let mut recorded = self.lock();
        let held = recorded.script.outcomes.as_mut();
        let last = held.and_then(VecDeque::back_mut).expect("an outcome");
        let Event::MessageSent(message) = &*last else {
            panic!("refused already");
        };
        *last = Event::SendFailed {
            conversation_id: message.conversation_id,
            client_msg_id: message.client_msg_id,
            kind: push_sdk::OutboxKind::Send,
            error,
        };
    }

    /// The server's word on a send.
    pub(super) fn outcome(&self, event: Event) {
        let mut recorded = self.lock();
        if let Some(held) = recorded.script.outcomes.as_mut() {
            return held.push_back(event);
        }
        drop(recorded);
        self.inject(event);
    }

    async fn think(&self) {
        let delay = self.lock().script.delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    pub(super) async fn scripted_kind(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        self.think().await;
        let mut recorded = self.lock();
        let known = recorded.conversations.get(&peer) == Some(&conversation);
        recorded.script.kinds.pop_front().unwrap_or(Ok(Some(known)))
    }

    pub(super) async fn scripted_relationship(
        &self,
        user: UserId,
    ) -> Result<ContactState, SdkError> {
        self.think().await;
        let mut recorded = self.lock();
        let known = recorded.contacts.get(&user).copied();
        let next = recorded.script.relationships.pop_front();
        next.unwrap_or(Ok(known.unwrap_or(ContactState::None)))
    }

    pub(super) async fn scripted_profiles(&self, users: &[UserId]) -> Result<Vec<Peer>, SdkError> {
        self.think().await;
        let mut recorded = self.lock();
        if let Some(error) = recorded.script.profiles.pop_front() {
            return Err(error);
        }
        let known = recorded.users.values();
        Ok(known
            .filter(|peer| users.contains(&peer.user_id))
            .cloned()
            .collect())
    }

    pub(super) fn scripted_chats(&self) -> Vec<(ConversationId, i64)> {
        let recorded = self.lock();
        let last = |chat: &ConversationId| {
            let history = recorded.script.history.iter();
            let here = history.filter(|message| message.conversation_id == *chat);
            here.filter_map(|message| message.seq).max().unwrap_or(0)
        };
        let chats = recorded.conversations.values();
        chats.map(|chat| (*chat, last(chat))).collect()
    }

    pub(super) async fn scripted_history(
        &self,
        conversation: ConversationId,
        (first, last): Range,
    ) -> Result<Vec<Message>, SdkError> {
        self.think().await;
        let mut messages = {
            let script = &mut self.lock().script;
            if let Some((chat, times)) = &mut script.refused
                && *chat == conversation
                && *times > 0
            {
                *times -= 1;
                return Err(SdkError::Invalid("no".to_owned()));
            }
            if script.is_history_failing
                && let Some(error) = script.history_error.take()
            {
                return Err(error);
            }
            script.history.clone()
        };
        messages.retain(|message| {
            message.conversation_id == conversation
                && message.seq.is_some_and(|seq| (first..=last).contains(&seq))
        });
        Ok(messages)
    }
}
