//! Events for the transport layer.
//!
//! After a commit, the service publishes typed events: which users have new log entries,
//! whose delivery or read position moved, whose contacts changed, and which devices must
//! disconnect. Events are best effort and ephemeral. They carry no message bodies, and
//! losing one only delays a client, because everything they announce is durable and can
//! be read back:
//!
//! - new entries through `sync`;
//! - contact changes through `list_contacts`;
//! - conversation flags (hidden, peer deleted) through `list_conversations`, where a
//!   flag change counts as a change for `changed_since`;
//! - receipt positions through `list_conversations` called without `changed_since`.
//!   `changed_since` reflects content changes only (a conversation created or an entry
//!   appended). Receipt positions do not move `updated_at`, so the busy conversation row
//!   is not written on every ack and read. A reconnecting client refreshes its ticks with
//!   one listing without `changed_since`;
//! - a kick through `identify`, which refuses a revoked device, and through the access
//!   token, which a password reset stops renewing: a lost kick leaves a socket open until
//!   the gateway next checks the device or the token (Plan 8).
//!
//! Activity and presence events are the exception: they announce nothing durable. A
//! missed activity is simply gone, which costs little because it expires after
//! [`ACTIVITY_TTL`](crate::ACTIVITY_TTL) anyway; presence is read back with the presence
//! batch read ([`Messaging::presence_viewable`](crate::Messaging::presence_viewable) and
//! the transport's presence states).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use push_audit::record::system::ConnectedBy;

use crate::activity::ActivityState;
use crate::attachments::Attachment;
use crate::audit::AuditDisclosure;
use crate::ids::{ComputerId, ConversationId, DeviceId, UserId};
use crate::model::{AgentSettings, ContactState, ContentType, Entry, OutgoingAction};
use crate::presence::PresenceView;
use crate::reactions::Reaction;

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// New log entries exist for these users; their devices should sync.
    EntriesAvailable { users: Vec<UserId> },
    /// Delivery or read positions changed in a conversation; push a receipt to `to`.
    Receipt {
        conversation: ConversationId,
        to: Vec<UserId>,
        receipt: ReceiptUpdate,
    },
    /// A contact relationship changed as seen by `user`. `None` means no relationship.
    ContactChanged {
        user: UserId,
        peer: UserId,
        state: Option<ContactState>,
    },
    /// `user`'s own read position moved, by reading or by sending; their other devices
    /// update their unread counts. Published to `user` only.
    ReadPositionChanged {
        user: UserId,
        conversation: ConversationId,
        read_seq: i64,
    },
    /// A message whose attachments changed state, as it now reads: the entry and its
    /// attachments, for every current member in `to` (sorted). Clients replace the entry they
    /// hold; the seq does not change.
    EntryUpdated {
        to: Vec<UserId>,
        entry: Box<Entry>,
        attachments: Vec<Attachment>,
        reactions: Vec<Reaction>,
    },
    /// A person's reaction to a message changed; push it to `to` (sorted), the person
    /// included. A lost one is read back through `sync_reactions`.
    ReactionChanged { to: Vec<UserId>, reaction: Reaction },
    /// `user` saw the reactions of the conversation up to `rev`, on any device. Published to
    /// `user` only. A lost one is read back through `unseen_reactions`.
    ReactionsSeen {
        user: UserId,
        conversation: ConversationId,
        rev: i64,
    },
    /// These devices must be disconnected at once (spec §5.3, §5.4). Published to the
    /// devices, not to their users. Repeating a kick is harmless.
    Kick {
        /// Sorted.
        devices: Vec<DeviceId>,
        reason: KickReason,
    },
    /// `user`'s activity in `conversation`; push to `to` (sorted). `ttl` is zero for idle.
    Activity {
        to: Vec<UserId>,
        conversation: ConversationId,
        user: UserId,
        state: ActivityState,
        label: Option<String>,
        ttl: TimeDelta,
    },
    /// `user`'s presence as `to` (sorted) may see it.
    Presence {
        to: Vec<UserId>,
        user: UserId,
        view: PresenceView,
    },
    /// `user`'s flags of a conversation changed: they hid or unhid it (on any device), a
    /// new message un-hid it, a direct peer was deleted, or agent deletion left a singleton group.
    /// Published to `user` only, with the current flags.
    ConversationFlags {
        user: UserId,
        conversation: ConversationId,
        hidden: bool,
        peer_deleted: bool,
    },
    /// A relationship of `owner`'s agent with `user` changed, as the agent sees it
    /// (`RequestedIn`: a request waits for the owner). Published to `owner` only.
    AgentContact {
        owner: UserId,
        agent: UserId,
        user: UserId,
        state: Option<ContactState>,
    },
    /// The owner changed `agent`'s settings (spec 2026-11-09 proactive agents, D8).
    /// Published to `agent` only.
    AgentSettings {
        agent: UserId,
        settings: AgentSettings,
    },
    /// An agent's outgoing action, as now stored: to the owner when it starts waiting and
    /// when it is resolved, to the agent when it is resolved. Published to `to` only.
    Outgoing { to: UserId, action: OutgoingAction },
    /// Contact requests of `user` are paused until `until`: `refused` of them were refused or
    /// declined in a short time. For the security log; no device hears of it.
    ContactRequestsPaused {
        user: UserId,
        until: DateTime<Utc>,
        refused: u32,
    },
    /// The computers of `owner`, or the sessions on them, changed. Published to `owner` only.
    ComputersChanged { owner: UserId },
    /// A computer was connected to `owner` that was not connected before. Published to `owner`
    /// only.
    ComputerConnected {
        owner: UserId,
        computer: ComputerId,
        name: String,
        by: ConnectedBy,
    },
    /// `user`'s flags of a conversation with its audit disclosure: the conversation started
    /// or stopped being recorded, or `user` joined it while recorded. Published to `user`
    /// only, while audit is on.
    AuditFlags {
        user: UserId,
        conversation: ConversationId,
        hidden: bool,
        peer_deleted: bool,
        audit: AuditDisclosure,
    },
}

/// A message that was stored for the first time, for whoever tells people whose app is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub conversation: ConversationId,
    pub sender: UserId,
    /// Every other current member, sorted. Agents are among them.
    pub recipients: Vec<UserId>,
    pub content_type: ContentType,
    /// A card with buttons or options: it waits for an answer.
    pub asks: bool,
    /// The server's time of the message.
    pub sent_at: DateTime<Utc>,
}

/// A session ended its work and waits for its owner, or asked them something in a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinishedWork {
    /// The direct chat of the two.
    pub conversation: ConversationId,
    pub session: UserId,
    pub owner: UserId,
    /// It waits for the answer to a question that no card can hold.
    pub asks: bool,
    pub at: DateTime<Utc>,
}

/// Why devices are kicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KickReason {
    /// The device was revoked: it must stop.
    DeviceRevoked,
    /// The user's password was reset at `reset_at`: every refresh token is revoked, so the
    /// device must sign in again. A connection whose access token was issued after the
    /// second of `reset_at` signed in after the reset and is not closed.
    PasswordReset { reset_at: DateTime<Utc> },
}

/// The positions a receipt reports.
///
/// Match this enum with a wildcard arm: later versions may report positions of other
/// kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReceiptUpdate {
    /// A direct conversation: the positions of the member whose position moved.
    /// `delivered_seq` is never below `read_seq`: a message read is a message delivered.
    Direct {
        user_id: UserId,
        delivered_seq: i64,
        read_seq: i64,
    },
    /// A group: every live message up to `all_read_seq` has been read, and every one up to
    /// `all_delivered_seq` delivered, by every current member other than its sender. Never
    /// per-member positions. `all_delivered_seq` is never below `all_read_seq`.
    ///
    /// The transport sends at most one of these per second per conversation, keeping the
    /// latest (spec §4.5); the domain publishes one for every change.
    Group {
        all_delivered_seq: i64,
        all_read_seq: i64,
    },
}

#[async_trait]
pub trait Notifier: Send + Sync {
    /// Called only after the triggering transaction committed, except for an
    /// `Event::Presence` from an announcement or from switching sharing on, which is
    /// published while the publishing transaction still holds the user's lock (see
    /// `Messaging::announce_presence`). The `Unknown` of a hide or a block comes after its
    /// commit. Best effort: it must not fail the operation that triggered it.
    async fn publish(&self, events: &[Event]);

    /// Kicks devices (a revocation or a password reset), after the commit. Unlike
    /// [`Self::publish`] a failure is reported: the relay that asked for the kick fails
    /// and the worker retries it, so a lost kick cannot leave a signed-out session open
    /// until its token expires. A repeated kick is harmless.
    async fn kick(&self, events: &[Event]) -> Result<(), String> {
        self.publish(events).await;
        Ok(())
    }

    /// A message was stored, and its transaction committed. Not called for a retry, an edit, a
    /// deletion, a reaction or a system entry. The sender waits for this call, so whoever has
    /// work to do must do it in the background.
    fn message_stored(&self, _message: NewMessage) {}

    /// A session of `work.owner` ended its work. The session waits for this call too.
    fn work_finished(&self, _work: FinishedWork) {}
}

/// Discards events.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopNotifier;

#[async_trait]
impl Notifier for NoopNotifier {
    async fn publish(&self, _events: &[Event]) {}
}

/// Records events. For tests; [`Self::fail_kicks`] makes its kicks fail.
#[derive(Debug, Default)]
pub struct RecordingNotifier {
    events: Mutex<Vec<Event>>,
    messages: Mutex<Vec<NewMessage>>,
    finished: Mutex<Vec<FinishedWork>>,
    failing_kicks: std::sync::atomic::AtomicBool,
}

impl RecordingNotifier {
    /// Returns and clears every event published so far, in publication order.
    pub fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().expect("notifier lock poisoned"))
    }

    /// Returns and clears every stored message told so far, in order.
    pub fn take_messages(&self) -> Vec<NewMessage> {
        std::mem::take(&mut *self.messages.lock().expect("notifier lock poisoned"))
    }

    /// Returns and clears every end of work told so far, in order.
    pub fn take_finished(&self) -> Vec<FinishedWork> {
        std::mem::take(&mut *self.finished.lock().expect("notifier lock poisoned"))
    }

    /// Makes kicks fail (and record nothing) until called again with `false`.
    pub fn fail_kicks(&self, failing: bool) {
        self.failing_kicks
            .store(failing, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl Notifier for RecordingNotifier {
    async fn publish(&self, events: &[Event]) {
        self.events
            .lock()
            .expect("notifier lock poisoned")
            .extend_from_slice(events);
    }

    async fn kick(&self, events: &[Event]) -> Result<(), String> {
        if self.failing_kicks.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("kicks are failing".to_owned());
        }
        self.publish(events).await;
        Ok(())
    }

    fn message_stored(&self, message: NewMessage) {
        let mut messages = self.messages.lock().expect("notifier lock poisoned");
        messages.push(message);
    }

    fn work_finished(&self, work: FinishedWork) {
        let mut finished = self.finished.lock().expect("notifier lock poisoned");
        finished.push(work);
    }
}

#[async_trait]
impl<T: Notifier + ?Sized> Notifier for Arc<T> {
    async fn publish(&self, events: &[Event]) {
        (**self).publish(events).await;
    }

    async fn kick(&self, events: &[Event]) -> Result<(), String> {
        (**self).kick(events).await
    }

    fn message_stored(&self, message: NewMessage) {
        (**self).message_stored(message);
    }

    fn work_finished(&self, work: FinishedWork) {
        (**self).work_finished(work);
    }
}
