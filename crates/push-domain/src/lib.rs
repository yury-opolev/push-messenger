//! Messaging rules for push-messenger.
//!
//! This crate holds the domain logic — contacts, conversations, the message log, delivery
//! and read positions — independent of storage and transport. Storage is reached through
//! the `Store` and `Tx` traits.

mod activity;
mod agent_chat_limit;
mod agents;
pub mod attachments;
pub mod audit;
pub mod blob;
pub mod calls;
pub mod clock;
mod computers;
mod contacts;
mod conversations;
mod correlation;
mod edit;
pub mod error;
mod groups;
mod hiding;
mod history;
mod ids;
pub mod inbound;
mod invites;
pub mod memory;
pub mod model;
pub mod notify;
mod outgoing;
mod presence;
mod push_subscriptions;
mod reactions;
mod read;
mod registry;
mod rich;
mod scan;
mod send;
mod send_attachments;
mod service;
mod sessions;
mod stops;
pub mod store;
mod sync;
pub mod system;
pub mod templates;
#[cfg(test)]
mod testing;
mod unseen_reactions;
pub mod validation;

pub use activity::{ACTIVITY_TTL, ActivityState, MAX_ACTIVITY_LABEL_CHARS, validate_label};
pub use agent_chat_limit::{AgentChatLimits, AgentChatTx};
pub use agents::{
    AGENT_PENDING_OUT_MAX, AGENT_REQUESTS_PER_DAY, AGENT_REQUESTS_PER_HOUR, AGENT_WAITING_IN_MAX,
    AGENT_WAITING_OUT_MAX, AgentConversation, OwnerAction,
};
pub use attachments::files::{
    AttachmentFileStore, AttachmentKind, FileMeta, FileUpload, ScanState, ScanTx, StorageLimit,
    StorageQuota, check_file_day_bytes, check_storage,
};
pub use attachments::upload_sessions::{
    ChunkRefusal, ChunkRetries, SessionLimits, UploadChunk, UploadSession, UploadSessionStore,
};
pub use attachments::{
    Attachment, AttachmentStore, GcReport, MAX_ATTACHMENTS_PER_MESSAGE, MAX_FILES_PER_MESSAGE,
    Quota, QuotaUsage, UPLOAD_TTL, check_quota,
};
pub use blob::{BlobPage, BlobRead, BlobStore, ByteStream};
pub use clock::{Clock, ManualClock, SystemClock};
pub use computers::{ComputerChange, ComputerChangeStep};
pub use contacts::{Block, BlockTx, ContactRefusalTx, ContactRequestLimits};
pub use correlation::SendCorrelation;
pub use edit::{DeleteMessage, EditText, MessageRef};
pub use error::{DomainError, DomainResult};
pub use history::HistoryPage;
pub use ids::{
    AttachmentId, CallId, ClientMsgId, ComputerId, ConversationId, DeviceId, MessageId,
    ReactionChangeId, UploadSessionId, UserId,
};
pub use invites::Redeem;
pub use memory::InMemoryStore;
pub use model::{
    AgentPolicy, AgentSettings, ContactState, ContactSummary, ContentType, Conversation,
    ConversationFlags, ConversationKind, ConversationOverview, ConversationState,
    ConversationSummary, DeviceState, Entry, EntryKind, GroupPositions, InboundPolicy, Invite,
    InviteRecord, Member, MemberState, OutgoingAction, OutgoingError, OutgoingKind, OutgoingPolicy,
    OutgoingPolicyChange, OutgoingState, Positions, Receipts, Role, SendReceipt, StoredTemplate,
    TemplateAction, TemplateEvent, TemplateStatus, direct_key,
};
pub use notify::{
    Event, FinishedWork, KickReason, NewMessage, NoopNotifier, Notifier, ReceiptUpdate,
    RecordingNotifier,
};
pub use outgoing::{
    CALL_GRANT, CALLS_PER_DAY, CHATS_PER_DAY, GROUPS_PER_DAY, INVITES_PER_DAY, OUTGOING_EXPIRY,
    RESOLVED_KEPT, WAITING_ACTIONS_MAX,
};
pub use presence::{MAX_PRESENCE_BATCH, PresenceView};
pub use push_subscriptions::{
    PASSWORD_RESET_MARGIN, PUSH_SUBSCRIPTION_LIFETIME, PushKind, PushKinds, PushSubscription,
    PushSubscriptionStore, PushTarget, SessionKinds, WhoKey, push_subscriptions_expire_before,
    push_subscriptions_reset_until,
};
pub use reactions::{
    MAX_EMOJI_BYTES, MAX_REACTION_CHANGES, MAX_REACTION_CURSORS, MAX_UNSEEN_REACTIONS,
    REACTION_CHANGE_KEPT, Reaction, ReactionChanges, ReactionCursor, ReactionTx, SetReaction,
    Unseen, validate_emoji,
};
pub use registry::{
    Catalog, MAX_CATALOG_PAGE, MAX_PENDING_PER_USER, PublisherOwner, ReviewAction, ReviewCommand,
};
pub use send::{SendMessage, SendText};
pub use service::{Messaging, Policy};
pub use sessions::AgentOwnerTx;
pub use stops::StopTx;
pub use store::{InsertOutcome, Store, Tx};
pub use sync::SyncBatch;
pub use system::{SYSTEM_EVENT_VERSION, SystemEvent};
pub use validation::{
    MAX_GROUP_MEMBERS, MAX_HISTORY_PAGE, MAX_INVITE_LIFETIME_SECS, MAX_INVITE_USES, MAX_SYNC_BATCH,
    MAX_TEXT_BYTES, MAX_TITLE_CHARS, MAX_UNREAD, MIN_INVITE_LIFETIME_SECS, ValidationError,
    validate_invite, validate_text, validate_title,
};
