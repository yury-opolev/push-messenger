//! push-sdk: the client core of push-messenger, which third-party apps embed (spec §8).
//!
//! It owns everything below the user interface: signing up and in through auth-svc
//! (email and password, a Microsoft Entra ID access token the app obtained, or an
//! agent's key through the app's [`AgentSigner`]), the device's credentials (in a
//! [`SecretStore`] the app provides), the WebSocket
//! connection to the gateway with its reconnects, a local SQLite store of conversations,
//! messages and contacts (encrypted as a whole when the app gives a key), the outbox that
//! sends messages, edits and deletes exactly once (with the images and files a message
//! carries, uploaded first), and one stream of events for the UI.
//!
//! The Node and C bindings (Plan 10) wrap this crate and add no logic. The public types
//! are therefore plain data: identifiers, strings, numbers and enums, with no lifetimes
//! or generics.
//!
//! The optional feature `calls-media` adds the `media` module: a native WebRTC audio peer for
//! calls (Rust 1.89 and CMake; docs/calls.md, "Media helper").

pub mod agent_actions;
mod agent_key;
mod attachments;
mod audit;
mod auth;
#[cfg(test)]
mod auth_api_tests;
mod auth_http;
mod calls;
mod cards;
mod client;
mod computers;
mod connection;
mod credentials;
mod download;
mod engine;
mod error;
mod file_name;
mod file_types;
mod file_upload;
mod files;
mod integrity;
mod key;
#[cfg(feature = "calls-media")]
pub mod media;
mod model;
mod outgoing;
mod owners;
mod policy;
mod profile;
mod reactions;
mod resumable;
mod secrets;
mod store;
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing;
mod upload;

pub use agent_actions::{AgentActionsOffer, RecordBatch};
pub use agent_key::{
    AGENT_ASSERTION_LIFETIME_S, AgentClaims, AgentPublicKey, AgentSigner, ComputerPurpose,
    SignerError, assemble_assertion,
};
pub use attachments::{
    AttachmentInfo, AttachmentLink, IMAGE_MEDIA_TYPES, ImageUpload, MAX_IMAGE_BYTES,
};
pub use audit::{AuditDisclosure, AuditReason, AuditSelf, InviteNotice};
pub use auth::{Device, Platform, Profile};
pub use calls::{
    CallDirection, CallEndReason, CallErrorCode, CallEvent, CallLogEntry, CallPage, CallState,
    CallStatus, IceCandidate, IceServer, IceServers, SdpKind,
};
pub use cards::{CardBook, CardCheck, CardRefusal, OpenCard};
pub use client::{Account, Calls, Client, Config, EDIT_WINDOW, Events};
pub use computers::{
    ComputerApi, ComputerConnection, ComputersConfig, ConnectCode, OtherSession, SessionSignIn,
};
pub use error::SdkError;
pub use files::{AttachmentKind, FileSource, MAX_FILE_BYTES, OutgoingFile, ScanState};
pub use key::DatabaseKey;
pub use model::{
    Activity, ActivityState, ConnectionState, Contact, ContactState, Conversation,
    ConversationKind, Event, Invite, Message, MessageKind, MessageStatus, OutboxKind, Presence,
    PresenceState,
};
pub use outgoing::{
    AgentSettings, InboundPolicy, OutgoingAction, OutgoingKind, OutgoingPolicy, OutgoingState,
};
pub use owners::{
    AgentContact, AgentConversation, AgentHistoryEntry, AgentHistoryPage, AgentPolicy,
    AgentRequest, OutgoingPolicies, OutgoingPolicyUpdate, OwnedAgent, OwnedAgentDevice,
    OwnedAgents, OwnerOutgoingAction,
};
pub use push_domain::{
    AttachmentId, CallId, ClientMsgId, ConversationId, DeviceId, MessageId, SendCorrelation, UserId,
};
pub use reactions::Reaction;
pub use secrets::{MemorySecretStore, SECRET_KEYS, SecretError, SecretStore};

#[cfg(test)]
mod tests {
    /// build.rs compiles SQLite3 Multiple Ciphers and libsqlite3-sys links to it, not to a
    /// system SQLite that would ignore the database key.
    #[test]
    fn the_linked_sqlite_can_encrypt() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        let version: String = connection
            .query_row("SELECT sqlite3mc_version()", [], |row| row.get(0))
            .unwrap();
        assert!(version.starts_with("SQLite3 Multiple Ciphers"), "{version}");
    }
}
