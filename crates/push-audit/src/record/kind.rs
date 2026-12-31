//! The kinds of records, their families and their payloads.

use serde::{Deserialize, Serialize};

use super::agent::{
    ActionTaken, ActionsDropped, LoopPaused, McpCall, PermissionDecided, TurnChanged,
};
use super::backfill::{
    BackfillFinished, BackfillStarted, ConversationBackfilled, MessageBackfilled,
};
use super::chat::{
    AttachmentAccessed, AttachmentScanned, AttachmentStored, CallEnded, MessageDeleted,
    MessageEdited, MessageSent,
};
use super::system::{
    AccountDeleted, AgentEnrolled, ComputerChanged, ContactChanged, ConversationCreated,
    ConversationHidden, ConversationRenamed, HeldActionDecided, InviteChanged, MembershipChanged,
    PolicyChanged,
};
use super::trail::{
    ArchiveUnverified, AttachmentCopyFailed, ConfigApplied, KeysDestroyed, OptOutChanged,
    OutboxQuarantined, RecordingChanged, SinkOutage, TrailAccessed,
};
use crate::choices::EventFamily;

/// Defines the kinds of records: each has a name, an optional family and a payload type.
///
/// A kind without a family is always recorded while audit is on, whatever `include` says.
macro_rules! kinds {
    ($($(#[$meta:meta])* $variant:ident = $name:literal, $family:expr;)+) => {
        /// The kind of a record, written as its name, such as `message.sent`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "&'static str")]
        pub enum RecordKind {
            $($(#[$meta])* $variant),+
        }

        impl RecordKind {
            /// Every kind, in the order of the schema.
            pub const ALL: &[RecordKind] = &[$(RecordKind::$variant),+];

            /// The name of the kind in a record.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(RecordKind::$variant => $name),+
                }
            }

            /// The event family that `include` selects this kind with.
            pub fn family(self) -> Option<EventFamily> {
                match self {
                    $(RecordKind::$variant => $family),+
                }
            }
        }

        /// What a record says. Each kind has its own payload.
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(tag = "kind", content = "payload")]
        pub enum Payload {
            $(#[serde(rename = $name)] $variant($variant)),+
        }

        impl Payload {
            /// The kind of this payload.
            pub fn kind(&self) -> RecordKind {
                match self {
                    $(Payload::$variant(_) => RecordKind::$variant),+
                }
            }
        }
    };
}

use EventFamily::{AgentActions, Attachments, Calls, Deletes, Edits, Messages, System};

kinds! {
    MessageSent = "message.sent", Some(Messages);
    MessageEdited = "message.edited", Some(Edits);
    MessageDeleted = "message.deleted", Some(Deletes);
    AttachmentStored = "attachment.stored", Some(Attachments);
    AttachmentAccessed = "attachment.accessed", Some(Attachments);
    AttachmentScanned = "attachment.scanned", Some(Attachments);
    CallEnded = "call.ended", Some(Calls);
    ConversationCreated = "conversation.created", Some(System);
    ConversationRenamed = "conversation.renamed", Some(System);
    MembershipChanged = "membership.changed", Some(System);
    ConversationHidden = "conversation.hidden", Some(System);
    ContactChanged = "contact.changed", Some(System);
    InviteChanged = "invite.changed", Some(System);
    PolicyChanged = "policy.changed", Some(System);
    AgentEnrolled = "agent.enrolled", Some(System);
    AccountDeleted = "account.deleted", Some(System);
    HeldActionDecided = "held_action.decided", Some(System);
    ComputerChanged = "computer.changed", Some(System);
    TurnChanged = "agent.turn", Some(AgentActions);
    ActionTaken = "agent.action", Some(AgentActions);
    McpCall = "mcp.call", Some(AgentActions);
    PermissionDecided = "permission.decided", Some(AgentActions);
    LoopPaused = "agent.loop_paused", Some(AgentActions);
    ActionsDropped = "agent.actions_dropped", Some(AgentActions);
    ConfigApplied = "audit.config", None;
    RecordingChanged = "recording.changed", None;
    OptOutChanged = "opt_out.changed", None;
    SinkOutage = "sink.outage", None;
    TrailAccessed = "audit.access", None;
    KeysDestroyed = "keys.destroyed", None;
    ArchiveUnverified = "archive.unverified", None;
    OutboxQuarantined = "outbox.quarantined", None;
    AttachmentCopyFailed = "attachment.copy_failed", None;
    BackfillStarted = "backfill.started", None;
    BackfillFinished = "backfill.finished", None;
    ConversationBackfilled = "conversation.backfilled", Some(System);
    MessageBackfilled = "message.backfilled", Some(Messages);
}

impl RecordKind {
    /// The kind with this name, if there is one.
    pub fn from_name(name: &str) -> Option<RecordKind> {
        RecordKind::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == name)
    }
}

impl From<RecordKind> for &'static str {
    fn from(kind: RecordKind) -> Self {
        kind.as_str()
    }
}

impl TryFrom<String> for RecordKind {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        RecordKind::from_name(&name).ok_or_else(|| format!("unknown record kind {name:?}"))
    }
}
