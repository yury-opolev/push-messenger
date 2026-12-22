//! The core's way to push-messenger: a small [`Messenger`] trait, the [`SdkMessenger`]
//! over a signed-in `push_sdk::Client`, and the [`TestMessenger`] tests drive the core with.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use push_domain::templates::{RichBody, builtins};
use push_sdk::{
    ActivityState, AgentSettings, AttachmentId, AttachmentInfo, AuditDisclosure, AuditSelf, Client,
    ClientMsgId, ContactState, ConversationId, ConversationKind, Event, Events, ImageUpload,
    InboundPolicy, Message, MessageId, MessageKind, MessageStatus, OutboxKind, OutgoingAction,
    OutgoingPolicy, Profile, SdkError, UserId,
};
use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::trail::{Trail, TrailLink};

pub use crate::rich_body::{param, template};
pub use call::Call;
pub use history::Range;

mod audit;
mod call;
mod history;
mod kinds;
mod script;

/// Events waiting for the core, as the SDK's own queue.
pub const EVENT_QUEUE: usize = 10_000;

/// What the core needs from push-messenger.
#[async_trait::async_trait]
pub trait Messenger: TrailLink + Send + Sync + 'static {
    /// The agent's own user id.
    fn me(&self) -> UserId;
    /// The agent's owner, from its own profile (`owner_user_id`).
    async fn owner(&self) -> Result<UserId, SdkError>;
    /// The direct conversation with `peer`, opened (OpenDirect) when new: the bridge
    /// asks it for the owner only (never gated); see [`Messenger::open_direct`].
    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError>;
    /// Queues a RICH body; the server may still refuse it (`Event::SendFailed`).
    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError>;
    /// Replaces the RICH body of the agent's message `id`.
    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<(), SdkError>;
    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError>;
    /// Live activity in `conversation`; fire and forget.
    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError>;
    /// The agent's own display name and handle, for the control channel's status.
    async fn profile(&self) -> Option<(String, String)> {
        None
    }
    /// The agent's owner as people see it: their display name and handle, from the
    /// agent's own profile (`owner_display_name`, `owner_handle`).
    async fn owner_name(&self) -> Option<(String, String)> {
        None
    }
    /// The agent's relationship with `user`, as the server says (`None` when unknown).
    async fn contact_state(&self, _user: UserId) -> Result<ContactState, SdkError> {
        Ok(ContactState::None)
    }
    /// Drops the connection and signs in again with a fresh assertion, then connects.
    async fn reconnect(&self) -> Result<(), SdkError> {
        Err(SdkError::Invalid("reconnect is not available".into()))
    }
    /// The verified user with `handle` (without the `@`).
    async fn lookup(&self, _handle: &str) -> Result<Peer, SdkError> {
        Err(not_available("lookup"))
    }
    /// The profiles among `users` the agent may see.
    async fn peers(&self, _users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        Err(not_available("profiles"))
    }
    /// Asks `user` to become a contact; the relationship now.
    async fn request_contact(&self, _user: UserId) -> Result<ContactState, SdkError> {
        Err(not_available("request_contact"))
    }
    /// The direct conversation with `peer`, opened as an agent action (the owner's
    /// outgoing policy for chats applies when it is new).
    async fn open_direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        self.direct(peer).await
    }
    /// The direct conversation with `peer` if there is one; never opens it (opening a
    /// chat is a gated action, only `send_message` does that).
    async fn existing_direct(&self, _peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        Err(not_available("conversations"))
    }
    /// Whether `conversation` is the direct conversation with `peer`; never opens one.
    /// `None`: not even the server says what kind of conversation it is.
    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError>;
    /// The texts in the conversation `id` from the first to the last `seq`, as the server
    /// has them.
    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError>;
    /// Whether the agent is a member of the group `group` (`false` when unknown).
    async fn is_group_member(&self, _group: ConversationId) -> Result<bool, SdkError> {
        Err(not_available("conversations"))
    }
    /// Creates a group of `members`; its id.
    async fn create_group(
        &self,
        _title: &str,
        _members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        Err(not_available("create_group"))
    }
    /// Adds `users` to the group `group`.
    async fn add_members(
        &self,
        _group: ConversationId,
        _users: Vec<UserId>,
    ) -> Result<(), SdkError> {
        Err(not_available("add_members"))
    }
    /// The agent's settings, as its owner set them.
    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        Err(not_available("agent_settings"))
    }
    /// The agent's actions waiting for its owner and those resolved lately, oldest first.
    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        Err(not_available("outgoing_actions"))
    }
    /// The stored `conversation`'s audit notice: `None` when it is not stored, `Some(None)`
    /// while audit is off.
    fn audit(&self, _conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        None
    }
    /// The agent's own stored audit status (`None` while audit is off).
    fn audit_status(&self) -> Option<AuditSelf> {
        None
    }
    /// The full image of `attachment` on `message` (its size and SHA-256 checked).
    async fn download_attachment(
        &self,
        _message: MessageId,
        _attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        Err(not_available("attachments"))
    }
    /// Queues a message of `images` (checked already) with `caption` in `conversation`.
    async fn send_images(
        &self,
        _conversation: ConversationId,
        _images: Vec<ImageUpload>,
        _caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        Err(not_available("attachments"))
    }
}

/// Another user, as the agent sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub user_id: UserId,
    /// Without the `@`; empty for a deleted account.
    pub handle: String,
    /// An agent (not a person).
    pub agent: bool,
    /// An agent's owner.
    pub owner: Option<UserId>,
}

impl From<Profile> for Peer {
    fn from(profile: Profile) -> Self {
        Self {
            user_id: profile.user_id,
            handle: profile.handle,
            agent: profile.kind == "agent",
            owner: profile.owner_user_id,
        }
    }
}

fn not_available(what: &str) -> SdkError {
    SdkError::Invalid(format!("{what} is not available"))
}

/// Signs the client in again and connects it (see [`Messenger::reconnect`]).
pub type Reconnect =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), SdkError>> + Send>> + Send + Sync>;

/// A [`Messenger`] over a signed-in client.
pub struct SdkMessenger {
    client: Client,
    me: UserId,
    reconnect: Option<Reconnect>,
    trail: Trail,
    listing: kinds::Listing,
}

impl SdkMessenger {
    /// `NotSignedIn` when the client has no signed-in account.
    pub fn new(client: Client) -> Result<Self, SdkError> {
        let me = client.account()?.ok_or(SdkError::NotSignedIn)?.user_id;
        let trail = Trail::new();
        trail.attach(Arc::new(client.clone()));
        Ok(Self {
            client,
            me,
            reconnect: None,
            trail,
            listing: kinds::Listing::default(),
        })
    }

    /// How [`Messenger::reconnect`] signs in again.
    pub fn with_reconnect(mut self, reconnect: Reconnect) -> Self {
        self.reconnect = Some(reconnect);
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Forwards the client's events into a channel the core reads.
    pub fn forward(mut events: Events) -> mpsc::Receiver<Event> {
        let (sender, receiver) = mpsc::channel(EVENT_QUEUE);
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if sender.send(event).await.is_err() {
                    return;
                }
            }
        });
        receiver
    }
}

impl TrailLink for SdkMessenger {
    fn trail(&self) -> &Trail {
        &self.trail
    }
}

#[async_trait::async_trait]
impl Messenger for SdkMessenger {
    fn me(&self) -> UserId {
        self.me
    }

    async fn owner(&self) -> Result<UserId, SdkError> {
        let profiles = self.client.profiles(vec![self.me]).await?;
        profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)
            .and_then(|profile| profile.owner_user_id)
            .ok_or_else(|| SdkError::Invalid("this account is not an owned agent".to_owned()))
    }

    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        Ok(self.client.open_direct(peer).await?.id)
    }

    async fn owner_name(&self) -> Option<(String, String)> {
        let profiles = self.client.profiles(vec![self.me]).await.ok()?;
        let profile = profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)?;
        Some((profile.owner_display_name?, profile.owner_handle?))
    }

    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError> {
        Ok(self.client.send_rich(conversation, body)?.client_msg_id)
    }

    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<(), SdkError> {
        self.client.edit(conversation, id, body).map(drop)
    }

    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError> {
        Ok(self.client.send(conversation, text)?.client_msg_id)
    }

    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError> {
        self.client.send_activity(conversation, state, label).await
    }

    async fn profile(&self) -> Option<(String, String)> {
        let profiles = match self.client.profiles(vec![self.me]).await {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::debug!(event = "profile_failed", code = error.code());
                return None;
            }
        };
        profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)
            .map(|profile| (profile.display_name, profile.handle))
    }

    async fn reconnect(&self) -> Result<(), SdkError> {
        match &self.reconnect {
            Some(reconnect) => reconnect().await,
            None => Err(SdkError::Invalid("reconnect is not available".into())),
        }
    }

    async fn contact_state(&self, user: UserId) -> Result<ContactState, SdkError> {
        let contacts = self.client.list_contacts().await?;
        Ok(contacts
            .into_iter()
            .find(|contact| contact.user_id == user)
            .map_or(ContactState::None, |contact| contact.state))
    }

    async fn lookup(&self, handle: &str) -> Result<Peer, SdkError> {
        self.client.lookup(handle).await.map(Peer::from)
    }

    async fn peers(&self, users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        let profiles = self.client.profiles(users).await?;
        Ok(profiles.into_iter().map(Peer::from).collect())
    }

    async fn request_contact(&self, user: UserId) -> Result<ContactState, SdkError> {
        Ok(self.client.request_contact(user).await?.state)
    }

    async fn is_group_member(&self, group: ConversationId) -> Result<bool, SdkError> {
        let is_group = |conversation: Option<push_sdk::Conversation>| {
            conversation.is_some_and(|conversation| conversation.kind == ConversationKind::Group)
        };
        if is_group(self.client.conversation(group)?) {
            return Ok(true);
        }
        // Not known on this device yet (created or joined since the last listing).
        let listed = self.client.list_conversations().await?;
        Ok(is_group(
            listed
                .into_iter()
                .find(|conversation| conversation.id == group),
        ))
    }

    async fn existing_direct(&self, peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        let find = |conversations: Vec<push_sdk::Conversation>| {
            conversations
                .into_iter()
                .find(|conversation| {
                    conversation.kind == ConversationKind::Direct && conversation.peer == Some(peer)
                })
                .map(|conversation| conversation.id)
        };
        if let Some(found) = find(self.client.conversations()?) {
            return Ok(Some(found));
        }
        // Not known on this device yet (opened since the last listing).
        Ok(find(self.client.list_conversations().await?))
    }

    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        let client = &self.client;
        self.listing.is_direct(client, conversation, peer).await
    }

    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError> {
        history::texts_in(&self.client, id, at).await
    }

    async fn create_group(
        &self,
        title: &str,
        members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        self.client.create_group(title, members).await
    }

    async fn add_members(&self, group: ConversationId, users: Vec<UserId>) -> Result<(), SdkError> {
        self.client.add_members(group, users).await
    }

    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        self.client.agent_settings().await
    }

    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        self.client.outgoing_actions().await
    }

    fn audit(&self, conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        Some(self.client.conversation(conversation).ok()??.audit)
    }

    fn audit_status(&self) -> Option<AuditSelf> {
        self.client.audit_status().ok()?
    }

    async fn download_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        self.client.download_attachment(message, attachment).await
    }

    async fn send_images(
        &self,
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.client
            .send_images(conversation, images, caption)
            .await
            .map(|message| message.client_msg_id)
    }
}

#[derive(Default)]
struct Recorded {
    calls: Vec<Call>,
    /// Peer → direct conversation.
    conversations: HashMap<UserId, ConversationId>,
    /// The server ids of the agent's stored messages.
    stored: HashMap<ClientMsgId, MessageId>,
    next_seq: i64,
    /// The next RICH sends the server refuses, with these errors.
    refusals: Vec<SdkError>,
    /// The agent's relationships (None for anyone else).
    contacts: HashMap<UserId, ContactState>,
    /// The users the server knows, by handle.
    users: HashMap<String, Peer>,
    /// The groups the agent is a member of.
    groups: HashSet<ConversationId>,
    /// What `outgoing_actions` answers.
    outgoing: Vec<OutgoingAction>,
    /// The next calls of a method (by its name) fail with these errors, in order.
    failures: HashMap<&'static str, VecDeque<SdkError>>,
    /// The inbound policy `agent_settings` answers (`None`: the default, owner only).
    inbound: Option<InboundPolicy>,
    /// The owner's `chats` policy is not `allowed`: opening a direct chat that does not
    /// exist yet (with anyone but the owner) fails with this error.
    chats_gate: Option<SdkError>,
    /// The full images of the attachments delivered, by id.
    attachments: HashMap<AttachmentId, Vec<u8>>,
    /// The next downloads wait for these before they return.
    download_holds: VecDeque<oneshot::Receiver<()>>,
    script: script::Script,
    /// The audit state the SDK stored (see [`audit`]).
    audit: audit::Stored,
    /// The ids the client would stamp on each send, in order.
    stamps: Vec<Option<push_sdk::SendCorrelation>>,
}

/// The agent's settings with `inbound`, the outgoing policies at the server's defaults.
pub fn settings(inbound: InboundPolicy) -> AgentSettings {
    AgentSettings {
        inbound,
        requests: OutgoingPolicy::Ask,
        chats: OutgoingPolicy::Ask,
        groups: OutgoingPolicy::Off,
        calls: OutgoingPolicy::Off,
    }
}

/// A [`Messenger`] for tests: records every call, plays the server (each send is stored
/// at once and reported as `MessageSent`, unless [`TestMessenger::fail_next_rich`]) and
/// injects the owner's and strangers' messages into the core's event channel.
pub struct TestMessenger {
    me: UserId,
    owner: UserId,
    events: mpsc::Sender<Event>,
    recorded: Mutex<Recorded>,
    changed: Notify,
    trail: Trail,
}

impl TestMessenger {
    /// The messenger and the event channel to hand to the core.
    pub fn new() -> (Arc<Self>, mpsc::Receiver<Event>) {
        let (events, receiver) = mpsc::channel(EVENT_QUEUE);
        let owner = UserId::new();
        let mut recorded = Recorded::default();
        recorded.users.insert(
            "test-owner".to_owned(),
            Peer {
                user_id: owner,
                handle: "test-owner".to_owned(),
                agent: false,
                owner: None,
            },
        );
        let messenger = Self {
            me: UserId::new(),
            owner,
            events,
            recorded: Mutex::new(recorded),
            changed: Notify::new(),
            trail: Trail::new(),
        };
        (Arc::new(messenger), receiver)
    }

    /// A user the server knows by `handle` (a person, or an agent of another owner);
    /// returns their id.
    pub fn add_user(&self, handle: &str, agent: bool) -> UserId {
        let user_id = UserId::new();
        self.lock().users.insert(
            handle.to_owned(),
            Peer {
                user_id,
                handle: handle.to_owned(),
                agent,
                owner: agent.then(UserId::new),
            },
        );
        user_id
    }

    /// An agent the server knows by `handle` whose owner is `owner`; returns its id.
    pub fn add_agent(&self, handle: &str, owner: UserId) -> UserId {
        let user_id = UserId::new();
        self.lock().users.insert(
            handle.to_owned(),
            Peer {
                user_id,
                handle: handle.to_owned(),
                agent: true,
                owner: Some(owner),
            },
        );
        user_id
    }

    /// What `agent_settings` answers from now on: `inbound`.
    pub fn set_inbound(&self, inbound: InboundPolicy) {
        self.lock().inbound = Some(inbound);
    }

    /// The owner changes the inbound policy: stored, and reported to the core.
    pub fn change_inbound(&self, inbound: InboundPolicy) {
        self.set_inbound(inbound);
        self.inject(Event::AgentSettingsChanged(settings(inbound)));
    }

    /// A group the agent is a member of.
    pub fn add_group(&self) -> ConversationId {
        let group = ConversationId::new();
        self.lock().groups.insert(group);
        group
    }

    /// The next call of `method` (`lookup`, `request_contact`, `open_direct`, `send_rich`,
    /// `create_group`, `add_members`, `outgoing_actions`, `agent_settings`) fails with
    /// `error`.
    pub fn fail_next(&self, method: &'static str, error: SdkError) {
        self.lock()
            .failures
            .entry(method)
            .or_default()
            .push_back(error);
    }

    /// As the server with the owner's `chats` policy at `ask` or `off`: from now on,
    /// opening a direct chat that does not exist yet fails with `error` (e.g.
    /// `waiting_for_owner`, which also leaves a waiting action for the owner).
    pub fn gate_chats(&self, error: SdkError) {
        self.lock().chats_gate = Some(error);
    }

    /// Whether a direct chat with `peer` exists (without creating it).
    pub fn has_direct(&self, peer: UserId) -> bool {
        self.lock().conversations.contains_key(&peer)
    }

    /// The peers the agent asked the server to open a direct chat with, in order.
    pub fn opened_directs(&self) -> Vec<UserId> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::OpenDirect { peer } => Some(peer),
                _ => None,
            })
            .collect()
    }

    /// What `outgoing_actions` answers from now on.
    pub fn set_outgoing(&self, actions: Vec<OutgoingAction>) {
        self.lock().outgoing = actions;
    }

    fn failure(&self, method: &'static str) -> Option<SdkError> {
        self.lock()
            .failures
            .get_mut(method)
            .and_then(VecDeque::pop_front)
    }

    pub fn owner_id(&self) -> UserId {
        self.owner
    }

    /// The direct conversation with `peer` (created on first use).
    pub fn conversation_with(&self, peer: UserId) -> ConversationId {
        *self.lock().conversations.entry(peer).or_default()
    }

    /// The direct conversation with the owner.
    pub fn conversation(&self) -> ConversationId {
        self.conversation_with(self.owner)
    }

    /// The next RICH send is refused by the server with `error` (`Event::SendFailed`).
    pub fn fail_next_rich(&self, error: SdkError) {
        self.lock().refusals.push(error);
    }

    /// The ids the sends carried, in order: the running turn's, or none.
    pub fn stamps(&self) -> Vec<Option<push_sdk::SendCorrelation>> {
        self.lock().stamps.clone()
    }

    /// Delivers `event` to the core.
    pub fn inject(&self, event: Event) {
        self.events
            .try_send(event)
            .expect("the core reads its events");
    }

    /// A message delivered from `sender` in `conversation`, with the next `seq`.
    pub fn message(
        &self,
        conversation: ConversationId,
        sender: UserId,
        kind: MessageKind,
        body: &str,
    ) -> Message {
        let seq = self.next_seq();
        Message {
            conversation_id: conversation,
            client_msg_id: ClientMsgId::new(),
            message_id: Some(MessageId::new()),
            seq: Some(seq),
            sender_id: sender,
            kind,
            body: Some(body.to_owned()),
            client_ts: None,
            server_ts: Some(now_us()),
            edited_at: None,
            deleted: false,
            status: MessageStatus::Received,
            answer_seq: None,
            card_seq: None,
            attachments: Vec::new(),
        }
    }

    /// The owner writes `text` to the agent; returns the delivered message.
    pub fn owner_says(&self, text: &str) -> Message {
        self.says(self.owner, text)
    }

    /// `sender` writes `text` in their direct conversation with the agent.
    pub fn says(&self, sender: UserId, text: &str) -> Message {
        let conversation = self.conversation_with(sender);
        let message = self.message(conversation, sender, MessageKind::Text, text);
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// The owner sends `images` (`(media type, bytes)`, the type as the server says it)
    /// with `caption`; returns the delivered message. Their full images are what
    /// `download_attachment` gives.
    pub fn owner_sends_images(&self, caption: &str, images: &[(&str, Vec<u8>)]) -> Message {
        self.sends_images(self.owner, caption, images)
    }

    /// `sender` sends `images` with `caption` in their direct conversation with the
    /// agent (see [`TestMessenger::owner_sends_images`]).
    pub fn sends_images(
        &self,
        sender: UserId,
        caption: &str,
        images: &[(&str, Vec<u8>)],
    ) -> Message {
        let conversation = self.conversation_with(sender);
        let mut message = self.message(conversation, sender, MessageKind::Text, caption);
        for (media_type, bytes) in images {
            let id = AttachmentId::new();
            self.lock().attachments.insert(id, bytes.clone());
            message.attachments.push(AttachmentInfo {
                id,
                media_type: (*media_type).to_owned(),
                size: bytes.len() as u64,
                width: 1,
                height: 1,
                thumbnail: Vec::new(),
                sha256: Vec::new(),
            });
        }
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// The next download (recorded at once) returns only once the sender is used or
    /// dropped.
    pub fn hold_next_download(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().download_holds.push_back(hold);
        release
    }

    /// The images sent: `(conversation, images, caption)`.
    pub fn sent_images(&self) -> Vec<(ConversationId, Vec<ImageUpload>, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendImages {
                    conversation,
                    images,
                    caption,
                } => Some((conversation, images, caption)),
                _ => None,
            })
            .collect()
    }

    /// Sets the agent's relationship with `user`.
    pub fn set_contact(&self, user: UserId, state: ContactState) {
        self.lock().contacts.insert(user, state);
    }

    /// `sender` answers the agent's card `card` (a `ClientMsgId` the core sent) with
    /// `values`, in the owner's conversation.
    pub fn answer_as(&self, sender: UserId, card: ClientMsgId, values: &[&str]) -> Message {
        self.answer_in(self.conversation(), sender, card, values)
    }

    /// `sender` answers the agent's card `card` with `values` in `conversation`.
    pub fn answer_in(
        &self,
        conversation: ConversationId,
        sender: UserId,
        card: ClientMsgId,
        values: &[&str],
    ) -> Message {
        let target = self
            .lock()
            .stored
            .get(&card)
            .copied()
            .expect("the card was stored");
        let body = json!({"card": target.to_string(), "values": values, "fallback": "answer"});
        let mut message =
            self.message(conversation, sender, MessageKind::Answer, &body.to_string());
        message.card_seq = Some(1);
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// The owner answers card `card` with `values`.
    pub fn answer(&self, card: ClientMsgId, values: &[&str]) -> Message {
        self.answer_as(self.owner, card, values)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// The RICH bodies sent (not edits), in order: `(id, body)`.
    pub fn sent_rich(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The edits made: `(id, body)`.
    pub fn edits(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::EditRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The plain texts sent: `(conversation, text)`.
    pub fn texts(&self) -> Vec<(ConversationId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendText {
                    conversation, text, ..
                } => Some((conversation, text)),
                _ => None,
            })
            .collect()
    }

    /// The activity sent, with repeats of the same state and label folded.
    pub fn activities(&self) -> Vec<(ActivityState, Option<String>)> {
        let mut shown: Vec<(ActivityState, Option<String>)> = Vec::new();
        for call in self.calls() {
            if let Call::Activity { state, label, .. } = call
                && shown.last() != Some(&(state, label.clone()))
            {
                shown.push((state, label));
            }
        }
        shown
    }

    /// The `text` of every `agent.reply@1` or `@2` sent (not edits), in order.
    pub fn reply_texts(&self) -> Vec<String> {
        self.sent_rich()
            .iter()
            .filter(|(_, body)| template(body).starts_with("agent.reply@"))
            .filter_map(|(_, body)| param(body, "text"))
            .collect()
    }

    /// Waits until `done` holds for the calls so far; panics after 60 s.
    pub async fn wait_until(&self, what: &str, done: impl Fn(&[Call]) -> bool) {
        wait(&self.changed, what, || done(&self.calls())).await;
    }

    fn record(&self, call: Call) {
        self.lock().calls.push(call);
        self.changed.notify_waiters();
    }

    fn next_seq(&self) -> i64 {
        let mut recorded = self.lock();
        recorded.next_seq += 1;
        recorded.next_seq
    }

    /// Plays the server for one of the agent's sends: its local echo, then stored or
    /// refused.
    fn stored(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        kind: MessageKind,
        body: &str,
        refusal: Option<SdkError>,
    ) {
        let mut message = self.message(conversation, self.me, kind, body);
        message.client_msg_id = id;
        message.status = MessageStatus::Pending;
        let (seq, message_id) = (message.seq, message.message_id);
        message.seq = None;
        message.message_id = None;
        self.inject(Event::MessageAdded(message.clone()));
        match refusal {
            Some(error) => self.inject(Event::SendFailed {
                conversation_id: conversation,
                client_msg_id: id,
                kind: OutboxKind::Send,
                error,
            }),
            None => {
                message.seq = seq;
                message.message_id = message_id;
                message.status = MessageStatus::Sent;
                if let Some(message_id) = message_id {
                    self.lock().stored.insert(id, message_id);
                }
                self.inject(Event::MessageSent(message));
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TrailLink for TestMessenger {
    fn trail(&self) -> &Trail {
        &self.trail
    }
}

#[async_trait::async_trait]
impl Messenger for TestMessenger {
    fn audit(&self, conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        self.lock().audit.conversations.get(&conversation).copied()
    }

    fn audit_status(&self) -> Option<AuditSelf> {
        self.lock().audit.status
    }

    fn me(&self) -> UserId {
        self.me
    }

    async fn owner(&self) -> Result<UserId, SdkError> {
        Ok(self.owner)
    }

    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        // The same OpenDirect as the agent's actions: only the owner is never gated.
        if peer == self.owner {
            return Ok(self.conversation_with(peer));
        }
        self.open_direct(peer).await
    }

    async fn existing_direct(&self, peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        Ok(self.lock().conversations.get(&peer).copied())
    }

    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        self.scripted_kind(conversation, peer).await
    }

    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError> {
        self.scripted_history(id, at).await
    }

    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError> {
        check_rich(body)?;
        if let Some(error) = self.failure("send_rich") {
            return Err(error);
        }
        let id = ClientMsgId::new();
        self.record(Call::SendRich {
            conversation,
            id,
            body: body.to_owned(),
        });
        let stamp = self.trail.correlation();
        self.lock().stamps.push(stamp);
        let refusal = {
            let mut recorded = self.lock();
            (!recorded.refusals.is_empty()).then(|| recorded.refusals.remove(0))
        };
        self.stored(conversation, id, MessageKind::Rich, body, refusal);
        Ok(id)
    }

    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<(), SdkError> {
        check_rich(body)?;
        self.record(Call::EditRich {
            conversation,
            id,
            body: body.to_owned(),
        });
        Ok(())
    }

    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError> {
        let id = ClientMsgId::new();
        self.record(Call::SendText {
            conversation,
            id,
            text: text.to_owned(),
        });
        self.stored(conversation, id, MessageKind::Text, text, None);
        Ok(id)
    }

    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError> {
        self.record(Call::Activity {
            conversation,
            state,
            label: label.map(str::to_owned),
        });
        Ok(())
    }

    async fn profile(&self) -> Option<(String, String)> {
        Some(("Coda on Devbox".into(), "coda-devbox".into()))
    }

    async fn owner_name(&self) -> Option<(String, String)> {
        Some(("Test Owner".into(), "test-owner".into()))
    }

    async fn reconnect(&self) -> Result<(), SdkError> {
        self.record(Call::Reconnect);
        Ok(())
    }

    async fn contact_state(&self, user: UserId) -> Result<ContactState, SdkError> {
        self.scripted_relationship(user).await
    }

    async fn lookup(&self, handle: &str) -> Result<Peer, SdkError> {
        self.record(Call::Lookup {
            handle: handle.to_owned(),
        });
        if let Some(error) = self.failure("lookup") {
            return Err(error);
        }
        self.lock()
            .users
            .get(handle)
            .cloned()
            .ok_or_else(|| server_error("not_found"))
    }

    async fn peers(&self, users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        self.record(Call::Peers {
            users: users.clone(),
        });
        self.scripted_profiles(&users).await
    }

    async fn request_contact(&self, user: UserId) -> Result<ContactState, SdkError> {
        self.record(Call::RequestContact { user });
        if let Some(error) = self.failure("request_contact") {
            return Err(error);
        }
        let mut recorded = self.lock();
        let state = recorded
            .contacts
            .entry(user)
            .or_insert(ContactState::RequestedOut);
        Ok(*state)
    }

    async fn open_direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        self.record(Call::OpenDirect { peer });
        if let Some(error) = self.failure("open_direct") {
            return Err(error);
        }
        {
            let recorded = self.lock();
            if let Some(error) = recorded
                .chats_gate
                .as_ref()
                .filter(|_| !recorded.conversations.contains_key(&peer))
            {
                return Err(error.clone());
            }
        }
        Ok(self.conversation_with(peer))
    }

    async fn is_group_member(&self, group: ConversationId) -> Result<bool, SdkError> {
        Ok(self.lock().groups.contains(&group))
    }

    async fn create_group(
        &self,
        title: &str,
        members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        self.record(Call::CreateGroup {
            title: title.to_owned(),
            members,
        });
        if let Some(error) = self.failure("create_group") {
            return Err(error);
        }
        Ok(self.add_group())
    }

    async fn add_members(&self, group: ConversationId, users: Vec<UserId>) -> Result<(), SdkError> {
        self.record(Call::AddMembers { group, users });
        match self.failure("add_members") {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        self.record(Call::AgentSettings);
        if let Some(error) = self.failure("agent_settings") {
            return Err(error);
        }
        let inbound = self.lock().inbound.unwrap_or(InboundPolicy::OwnerOnly);
        Ok(settings(inbound))
    }

    async fn download_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        self.record(Call::DownloadAttachment {
            message,
            attachment,
        });
        let hold = self.lock().download_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        if let Some(error) = self.failure("download_attachment") {
            return Err(error);
        }
        self.lock()
            .attachments
            .get(&attachment)
            .cloned()
            .ok_or_else(|| server_error("not_found"))
    }

    async fn send_images(
        &self,
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.record(Call::SendImages {
            conversation,
            images,
            caption: caption.to_owned(),
        });
        if let Some(error) = self.failure("send_images") {
            return Err(error);
        }
        let id = ClientMsgId::new();
        self.stored(conversation, id, MessageKind::Text, caption, None);
        Ok(id)
    }

    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        self.record(Call::OutgoingActions);
        if let Some(error) = self.failure("outgoing_actions") {
            return Err(error);
        }
        Ok(self.lock().outgoing.clone())
    }
}

/// A server refusal with `code`, as the gateway or auth-svc sends it.
pub fn server_error(code: &str) -> SdkError {
    SdkError::Server {
        code: code.to_owned(),
        message: code.replace('_', " "),
        retryable: false,
        retry_after_s: None,
        action_id: None,
    }
}

/// As the server does: a RICH body must fit its (built-in) template.
fn check_rich(body: &str) -> Result<(), SdkError> {
    let invalid = |error: String| SdkError::Invalid(error);
    let parsed = RichBody::parse(body.as_bytes()).map_err(|error| invalid(error.to_string()))?;
    let definition = builtins()
        .into_iter()
        .find(|definition| definition.template_ref() == parsed.template)
        .ok_or_else(|| invalid("not a built-in template".to_owned()))?;
    parsed
        .check(&definition)
        .map_err(|error| invalid(error.to_string()))
}

/// Now, in Unix microseconds (the server's `server_ts`).
fn now_us() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(now.as_micros()).unwrap_or(i64::MAX)
}

/// Waits until `done()` holds, rechecking whenever `changed` is notified; panics after 60 s.
pub(crate) async fn wait(changed: &Notify, what: &str, done: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let notified = changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if done() {
            return;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            panic!("timed out waiting for {what}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = r#"{"tpl":"agent.reply@1","params":{"text":"hi"},"fallback":"hi"}"#;

    #[tokio::test]
    async fn sends_are_echoed_then_stored() {
        let (messenger, mut events) = TestMessenger::new();
        let conversation = messenger.conversation();
        let id = messenger.send_rich(conversation, REPLY).unwrap();
        let Some(Event::MessageAdded(echo)) = events.recv().await else {
            panic!("the local echo");
        };
        assert_eq!((echo.client_msg_id, echo.sender_id), (id, messenger.me()));
        assert_eq!(echo.seq, None);
        let Some(Event::MessageSent(sent)) = events.recv().await else {
            panic!("stored");
        };
        assert_eq!(sent.client_msg_id, id);
        assert!(sent.seq.is_some() && sent.message_id.is_some());
        assert_eq!(messenger.reply_texts(), ["hi"]);
    }

    #[tokio::test]
    async fn a_refused_rich_send_fails() {
        let (messenger, mut events) = TestMessenger::new();
        messenger.fail_next_rich(SdkError::Invalid("no".into()));
        let id = messenger
            .send_rich(messenger.conversation(), REPLY)
            .unwrap();
        events.recv().await;
        let Some(Event::SendFailed {
            client_msg_id,
            error,
            ..
        }) = events.recv().await
        else {
            panic!("refused");
        };
        assert_eq!((client_msg_id, error.code()), (id, "invalid"));
    }

    #[test]
    fn bodies_that_do_not_fit_their_template_are_invalid() {
        let (messenger, _events) = TestMessenger::new();
        let unknown = r#"{"tpl":"agent.nope@1","params":{},"fallback":"x"}"#;
        assert!(
            messenger
                .send_rich(messenger.conversation(), unknown)
                .is_err()
        );
        let missing = r#"{"tpl":"agent.approval@1","params":{},"fallback":"x"}"#;
        assert!(
            messenger
                .send_rich(messenger.conversation(), missing)
                .is_err()
        );
        assert!(messenger.calls().is_empty());
    }

    #[tokio::test]
    async fn answers_name_the_stored_card() {
        let (messenger, mut events) = TestMessenger::new();
        let id = messenger
            .send_rich(messenger.conversation(), REPLY)
            .unwrap();
        events.recv().await;
        let Some(Event::MessageSent(card)) = events.recv().await else {
            panic!("stored");
        };
        let answer = messenger.answer(id, &["approve"]);
        let body: serde_json::Value =
            serde_json::from_str(answer.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["card"], card.message_id.unwrap().to_string());
        assert_eq!(answer.sender_id, messenger.owner_id());
        assert_eq!(answer.kind, MessageKind::Answer);
    }

    #[test]
    fn activities_fold_repeats() {
        let (messenger, _events) = TestMessenger::new();
        for (state, label) in [
            (ActivityState::Working, Some("thinking")),
            (ActivityState::Working, Some("thinking")),
            (ActivityState::Idle, None),
        ] {
            messenger.record(Call::Activity {
                conversation: messenger.conversation(),
                state,
                label: label.map(str::to_owned),
            });
        }
        assert_eq!(
            messenger.activities(),
            [
                (ActivityState::Working, Some("thinking".to_owned())),
                (ActivityState::Idle, None)
            ]
        );
    }
}
