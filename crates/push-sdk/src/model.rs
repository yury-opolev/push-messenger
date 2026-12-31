//! The data the SDK hands to apps: plain values with no lifetimes or generics, so the
//! bindings can copy them across the FFI boundary.
//!
//! Times are microseconds since the Unix epoch, UTC, as on the wire; `seq` numbers are the
//! conversation log's positions (spec §4.8).
//!
//! `Debug` never shows what people wrote: message bodies and group titles appear as their
//! length only, so a `{:?}` in an app's log carries no message content.

use push_domain::{ClientMsgId, ConversationId, MessageId, UserId};
use push_proto::v1;

use crate::SdkError;
use crate::attachments::AttachmentInfo;
use crate::audit::{AuditDisclosure, AuditSelf};
use crate::calls::CallEvent;
use crate::outgoing::{AgentSettings, OutgoingAction};
use crate::reactions::Reaction;

/// What kind of conversation it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConversationKind {
    /// Two users who are accepted contacts.
    Direct,
    /// A group. Agents create them and add members (`create_group`, `add_members`); an
    /// app sees the groups its user is a member of.
    Group,
    /// Learned from a delivery before any listing; the next listing tells.
    Unknown,
}

impl ConversationKind {
    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Unknown => 0,
            Self::Direct => 1,
            Self::Group => 2,
        }
    }

    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Direct,
            2 => Self::Group,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn from_wire(kind: v1::ConversationKind) -> Self {
        match kind {
            v1::ConversationKind::Direct => Self::Direct,
            v1::ConversationKind::Group => Self::Group,
            v1::ConversationKind::Unspecified => Self::Unknown,
        }
    }
}

/// What `Debug` shows instead of a text: its length.
pub(crate) struct Redacted(pub usize);

impl std::fmt::Debug for Redacted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "<{} bytes>", self.0)
    }
}

pub(crate) fn redacted(text: &Option<String>) -> Option<Redacted> {
    text.as_ref().map(|text| Redacted(text.len()))
}

/// A conversation as this device knows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Conversation {
    pub id: ConversationId,
    pub kind: ConversationKind,
    /// The other member of a direct conversation.
    pub peer: Option<UserId>,
    /// Groups only.
    pub title: Option<String>,
    /// The highest `seq` known in the log.
    pub last_seq: i64,
    /// The user's own read position.
    pub read_seq: i64,
    /// Messages from others after `read_seq`, at most 100 ("99+").
    pub unread: u32,
    /// Direct: everything up to here reached one of the peer's devices.
    pub peer_delivered_seq: i64,
    /// Direct: everything up to here was read by the peer.
    pub peer_read_seq: i64,
    /// When it was created or last appended to.
    pub updated_at: i64,
    /// The user hid this direct conversation (on any of their devices); a new message
    /// shows it again. The app decides whether to show hidden conversations.
    pub hidden: bool,
    /// Direct only: the peer's account was deleted (their profile is a tombstone).
    pub peer_deleted: bool,
    /// A direct chat an agent opened with someone other than its owner, or a group an
    /// agent created.
    pub started_by_agent: bool,
    /// Set while audit is on: whether the conversation is recorded (docs/audit-trail.md).
    /// Absent for a group the user left.
    pub audit: Option<AuditDisclosure>,
}

impl std::fmt::Debug for Conversation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Conversation")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("peer", &self.peer)
            .field("title", &redacted(&self.title))
            .field("last_seq", &self.last_seq)
            .field("read_seq", &self.read_seq)
            .field("unread", &self.unread)
            .field("peer_delivered_seq", &self.peer_delivered_seq)
            .field("peer_read_seq", &self.peer_read_seq)
            .field("updated_at", &self.updated_at)
            .field("hidden", &self.hidden)
            .field("peer_deleted", &self.peer_deleted)
            .field("started_by_agent", &self.started_by_agent)
            .field("audit", &self.audit)
            .finish()
    }
}

/// What a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageKind {
    /// Text from a user.
    Text,
    /// A system entry: its body is a small JSON document (spec §6).
    System,
    /// A card from an approved template: its body is JSON
    /// `{"tpl", "params", "fallback"}` (docs/rich-messages.md).
    Rich,
    /// An answer to a card in the same conversation: its body is JSON
    /// `{"card", "values", "fallback"}`.
    Answer,
}

impl MessageKind {
    /// The wire's content type number, as the store keeps it.
    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Text => 1,
            Self::System => 2,
            Self::Rich => 3,
            Self::Answer => 4,
        }
    }

    /// Any other number is text, as older SDKs stored unknown content types.
    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            2 => Self::System,
            3 => Self::Rich,
            4 => Self::Answer,
            _ => Self::Text,
        }
    }

    pub(crate) fn content_type(self) -> v1::ContentType {
        match self {
            Self::Text => v1::ContentType::Text,
            Self::System => v1::ContentType::SystemEvent,
            Self::Rich => v1::ContentType::Rich,
            Self::Answer => v1::ContentType::Answer,
        }
    }
}

/// Where one of the user's own messages stands (spec §4.4). Others' messages are
/// [`MessageStatus::Received`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MessageStatus {
    /// In the outbox, not stored by the server yet.
    Pending,
    /// Stored by the server.
    Sent,
    /// Reached one of the peer's devices.
    Delivered,
    /// The peer read it.
    Read,
    /// Someone else's message.
    Received,
}

/// A message in a conversation, in its current state.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub conversation_id: ConversationId,
    /// Chosen by the sending device; stable from the moment it was queued.
    pub client_msg_id: ClientMsgId,
    /// The server's id, once stored.
    pub message_id: Option<MessageId>,
    /// The position in the log, once stored.
    pub seq: Option<i64>,
    pub sender_id: UserId,
    pub kind: MessageKind,
    /// The text; `None` once deleted.
    pub body: Option<String>,
    pub client_ts: Option<i64>,
    pub server_ts: Option<i64>,
    pub edited_at: Option<i64>,
    pub deleted: bool,
    pub status: MessageStatus,
    /// Cards ([`MessageKind::Rich`]): the `seq` of the answer that closed the card, once
    /// answered. An answered card cannot be edited or answered again.
    pub answer_seq: Option<i64>,
    /// Answers ([`MessageKind::Answer`]): the `seq` of the card they answer, once known.
    pub card_seq: Option<i64>,
    /// Text: its images, in order, with their thumbnails (docs/attachments.md); the body
    /// is their caption and may be empty. Empty for a message without images, a deleted
    /// one, and the user's own until the server delivers it back (`send_images` holds
    /// the images until then).
    pub attachments: Vec<AttachmentInfo>,
    /// A text of a session's agent to another agent of the same owner: whether the session worked
    /// without its owner's approval then. The server lets nobody else say it. `None`: not said.
    pub approvals_off: Option<bool>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Message")
            .field("conversation_id", &self.conversation_id)
            .field("client_msg_id", &self.client_msg_id)
            .field("message_id", &self.message_id)
            .field("seq", &self.seq)
            .field("sender_id", &self.sender_id)
            .field("kind", &self.kind)
            .field("body", &redacted(&self.body))
            .field("client_ts", &self.client_ts)
            .field("server_ts", &self.server_ts)
            .field("edited_at", &self.edited_at)
            .field("deleted", &self.deleted)
            .field("status", &self.status)
            .field("answer_seq", &self.answer_seq)
            .field("card_seq", &self.card_seq)
            .field("attachments", &self.attachments)
            .field("approvals_off", &self.approvals_off)
            .finish()
    }
}

/// The user's relationship with another user, as the user sees it (spec §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContactState {
    None,
    /// The user asked them.
    RequestedOut,
    /// They asked the user.
    RequestedIn,
    Accepted,
    /// The user blocked them.
    Blocked,
}

impl ContactState {
    pub(crate) fn from_wire(state: v1::ContactState) -> Self {
        match state {
            v1::ContactState::None => Self::None,
            v1::ContactState::RequestedOut => Self::RequestedOut,
            v1::ContactState::RequestedIn => Self::RequestedIn,
            v1::ContactState::Accepted => Self::Accepted,
            v1::ContactState::Blocked => Self::Blocked,
        }
    }

    pub(crate) fn code(self) -> i64 {
        match self {
            Self::None => 0,
            Self::RequestedOut => 1,
            Self::RequestedIn => 2,
            Self::Accepted => 3,
            Self::Blocked => 4,
        }
    }

    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            1 => Self::RequestedOut,
            2 => Self::RequestedIn,
            3 => Self::Accepted,
            4 => Self::Blocked,
            _ => Self::None,
        }
    }
}

/// One of the user's relationships.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Contact {
    pub user_id: UserId,
    pub state: ContactState,
    /// Set while audit is on, for a request the user may accept, or one that made them
    /// contacts: whether their direct conversation would be recorded. Show it before
    /// accepting. A contact event carries none: list the contacts to read it.
    pub audit: Option<AuditDisclosure>,
}

impl Contact {
    /// A relationship with no audit notice.
    pub fn new(user_id: UserId, state: ContactState) -> Self {
        Self {
            user_id,
            state,
            audit: None,
        }
    }

    /// `None` when it names no user.
    pub(crate) fn from_wire(contact: &v1::Contact) -> Option<Self> {
        Some(Self {
            user_id: UserId(uuid::Uuid::from_slice(&contact.user_id).ok()?),
            state: ContactState::from_wire(contact.state()),
            audit: AuditDisclosure::from_wire(contact.audit.as_ref()),
        })
    }
}

/// An invite code to share as a link or QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Ten characters of Crockford base32.
    pub code: String,
    pub expires_at: i64,
    pub max_uses: u32,
    pub uses: u32,
}

/// What an outbox entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutboxKind {
    Send,
    Edit,
    Delete,
}

impl OutboxKind {
    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Send => 1,
            Self::Edit => 2,
            Self::Delete => 3,
        }
    }

    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            2 => Self::Edit,
            3 => Self::Delete,
            _ => Self::Send,
        }
    }
}

/// What a member is doing in a conversation, as live activity (not stored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityState {
    Typing,
    Working,
    /// Waiting for the others (an agent with a card open).
    Waiting,
    /// Nothing any more: stop showing the activity at once.
    Idle,
}

impl ActivityState {
    pub(crate) fn to_wire(self) -> v1::ActivityState {
        match self {
            Self::Typing => v1::ActivityState::Typing,
            Self::Working => v1::ActivityState::Working,
            Self::Waiting => v1::ActivityState::Waiting,
            Self::Idle => v1::ActivityState::Idle,
        }
    }

    pub(crate) fn from_wire(state: v1::ActivityState) -> Option<Self> {
        match state {
            v1::ActivityState::Typing => Some(Self::Typing),
            v1::ActivityState::Working => Some(Self::Working),
            v1::ActivityState::Waiting => Some(Self::Waiting),
            v1::ActivityState::Idle => Some(Self::Idle),
            v1::ActivityState::Unspecified => None,
        }
    }
}

/// Another member's live activity in a conversation. A newer one from the same user and
/// conversation replaces it.
#[derive(Clone, PartialEq, Eq)]
pub struct Activity {
    pub conversation_id: ConversationId,
    pub user_id: UserId,
    pub state: ActivityState,
    /// Plain text to show inert (never as links or markup).
    pub label: Option<String>,
    /// When to stop showing it: unix ms on this device's clock (receive time + ttl).
    /// Idle: the receive time.
    pub expires_at_ms: i64,
}

impl std::fmt::Debug for Activity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Activity")
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("state", &self.state)
            .field("label", &redacted(&self.label))
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Whether a user is online, as the user may see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresenceState {
    /// Not visible: not an accepted contact, blocked, sharing off on either side, or no
    /// such user. These cases look the same on purpose.
    Unknown,
    /// At least one of the user's devices is connected.
    Online,
    Offline,
}

impl PresenceState {
    pub(crate) fn from_wire(state: v1::PresenceState) -> Self {
        match state {
            v1::PresenceState::Online => Self::Online,
            v1::PresenceState::Offline => Self::Offline,
            v1::PresenceState::Unknown => Self::Unknown,
        }
    }
}

/// A user's presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Presence {
    pub user_id: UserId,
    pub state: PresenceState,
    /// Offline only: unix ms, a whole minute.
    pub last_seen_ms: Option<i64>,
}

impl Presence {
    /// `None` when it names no user.
    pub(crate) fn from_wire(presence: &v1::Presence) -> Option<Self> {
        let user_id = UserId(uuid::Uuid::from_slice(&presence.user_id).ok()?);
        let state = PresenceState::from_wire(presence.state());
        let last_seen_ms = presence
            .last_seen
            .filter(|_| state == PresenceState::Offline)
            .map(|micros| micros.div_euclid(1_000));
        Some(Self {
            user_id,
            state,
            last_seen_ms,
        })
    }
}

/// The connection to the gateway (spec §7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    /// Not connecting: the app has not called `connect`, or called `disconnect`.
    Offline,
    /// Opening the socket and identifying.
    Connecting,
    /// `Ready`: deliveries flow and the outbox sends.
    Connected,
    /// Waiting before the next attempt, after attempt number `attempt` failed.
    Reconnecting { attempt: u32, retry_in_ms: u64 },
    /// The credentials are no longer accepted (a password reset, or the refresh token was
    /// refused): sign in again. Local data and the outbox are kept for the same user.
    SignedOut,
    /// The server revoked this device (close code 4003): the client stopped and
    /// reconnects only when the app calls `connect` again. Local data is kept.
    DeviceRemoved,
    /// Another copy of this app's data took over the device's connection (close code
    /// 4007): the same app opened twice, or restored on a second machine. The device is
    /// still signed in and local data is kept; the client stopped and reconnects only
    /// when the app calls `connect` again (which takes the connection back).
    OpenedElsewhere,
    /// The session of this agent is open in another program (close code 4008): the client
    /// stopped and reconnects only when the app calls `connect` again. The place is free once
    /// the other program has ended.
    SessionInUse,
}

impl ConnectionState {
    /// Why nothing can be sent until the app acts; `None` while the client is offline, connects
    /// or is connected.
    pub(crate) fn stop_reason(self) -> Option<SdkError> {
        Some(match self {
            Self::SignedOut => SdkError::NotSignedIn,
            Self::DeviceRemoved => SdkError::DeviceRemoved,
            Self::OpenedElsewhere => SdkError::OpenedElsewhere,
            Self::SessionInUse => SdkError::SessionInUse,
            _ => return None,
        })
    }
}

/// What the SDK tells the UI, in one ordered stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    ConnectionStateChanged(ConnectionState),
    /// A message the UI has not seen: the user's own just queued (the local echo), or one
    /// delivered.
    MessageAdded(Message),
    /// One of the user's messages was stored by the server: it has its `seq` now.
    MessageSent(Message),
    MessageEdited(Message),
    /// A message was deleted: its body is gone.
    MessageDeleted(Message),
    /// A person set, changed or removed a reaction. Read all of a message with `reactions`.
    ReactionChanged(Reaction),
    /// The server refused a send, edit or delete for good (not a contact, the time
    /// window passed, …). It left the outbox; a refused message's local echo is removed.
    SendFailed {
        conversation_id: ConversationId,
        client_msg_id: ClientMsgId,
        kind: OutboxKind,
        error: SdkError,
    },
    /// The peer's positions moved: the user's messages up to them are delivered or read.
    ReceiptChanged {
        conversation_id: ConversationId,
        peer_delivered_seq: i64,
        peer_read_seq: i64,
    },
    /// A conversation appeared or its summary changed (last message, read position,
    /// unread count).
    ConversationChanged(Conversation),
    ContactChanged(Contact),
    /// A conversation's audit state changed, or the user joined a recorded conversation
    /// (docs/audit-trail.md): show the notice. The stored conversation holds it too, when
    /// it is stored already.
    AuditChanged {
        conversation_id: ConversationId,
        audit: AuditDisclosure,
    },
    /// The user's own audit status changed: from a connection's `Ready`, an opt-out here or
    /// on another device, or a refresh. `None`: audit is off.
    AuditStatusChanged(Option<AuditSelf>),
    /// Another member's live activity in a conversation changed: show it until its
    /// `expires_at_ms` unless a newer one from the same user and conversation replaces
    /// it; [`ActivityState::Idle`] clears it at once. Only while connected; not stored.
    ActivityChanged(Activity),
    /// A user's presence changed, or became visible or invisible
    /// ([`PresenceState::Unknown`]). Only while connected; not stored: read the current
    /// presence with `get_presence` after connecting.
    PresenceChanged(Presence),
    /// Something happened to a call (docs/calls.md). Only while connected with calls
    /// available; not stored.
    Call(CallEvent),
    /// A request to one of the user's agents waits for the user's decision (approve,
    /// decline or block through the owner methods). Only while connected; not stored:
    /// list the waiting requests with `agent_requests`.
    AgentRequestWaiting {
        agent: UserId,
        requester: UserId,
    },
    /// Another relationship of one of the user's agents changed, as the agent sees it
    /// (accepted, ended, blocked, its own request). Only while connected; not stored.
    AgentContactChanged {
        agent: UserId,
        user: UserId,
        state: ContactState,
    },
    /// The user is an agent and its owner changed its settings. Only while connected; not
    /// stored: read them with `agent_settings` after connecting.
    AgentSettingsChanged(AgentSettings),
    /// One of the user's agents' actions started waiting for the user's decision
    /// (approve or decline through the owner methods), or one was resolved; or the user
    /// is an agent and one of its own actions was resolved. Only while connected; not
    /// stored: list them with `agent_outgoing` (owners) or `outgoing_actions` (agents).
    OutgoingActionChanged(OutgoingAction),
    /// Sign in again (a password reset, or the credentials were refused). Also reported
    /// as [`ConnectionState::SignedOut`].
    SignedOut,
    /// This device was removed. Also reported as [`ConnectionState::DeviceRemoved`].
    DeviceRemoved,
    /// This device's data was opened elsewhere. Also reported as
    /// [`ConnectionState::OpenedElsewhere`].
    OpenedElsewhere,
    /// The app stopped reading events and the queue filled up (10,000 events): newer ones
    /// were dropped, and this event stands in their place. Nothing was lost from the
    /// store: reload what the UI shows from the client's local data (conversations,
    /// messages, contacts).
    EventsLost,
}
