//! push-message-svc: the messaging core of push-messenger (spec §2) as a gRPC service.
//!
//! It owns the `messaging` schema (through `push-store`), answers the gateway's calls on
//! behalf of connected devices (every client frame of spec §7.1), records the users and
//! devices the worker relays from auth-svc and, after every commit, rings the affected
//! users' Redis channels so their gateways sync them, and kicks revoked devices. It also
//! fans out live activity, reads the presence the gateways record in Redis and announces
//! its changes to contacts, keeps the template registry for auth-svc and seeds the
//! built-in templates, and, with calls enabled, runs the call engine (voice calls design,
//! docs/superpowers/specs/2026-11-03-voice-calls-design.md).

mod agent_actions;
mod agent_chats;
mod attachment_bytes;
mod attachment_ops;
mod attachment_settings;
mod attachment_tasks;
mod attachments;
mod audit;
mod audit_backfill;
mod audit_run;
mod blocklist;
pub use blocklist::{BlocklistError, HashBlocklist};
mod files_config;
pub use attachment_ops::attachment_operation;
pub use files_config::{FilesConfig, ScanConfig, ScanMode, ScanToken};
mod byte_config;
pub use attachment_bytes::AttachmentBytes;
pub use byte_config::ByteConfig;
mod call_engine;
pub mod calls;
mod computers;
mod config;
mod contact_requests;
mod convert;
mod correlation;
mod directory_server;
mod disclosure;
mod grpc;
mod listeners;
mod message_push;
mod metrics;
mod migrate;
mod notify;
mod owners;
mod presence;
mod push_retention;
mod push_rpc;
mod reactions;
mod requests;
mod scan;
mod server;
mod sizes;
mod templates;
mod verify_stream;
pub mod web_push;

pub use attachments::{
    AttachmentSettings, AttachmentsApi, LinkKeys, UploadSessionsApi, attachment_routes,
    collect_garbage, link_path, run_garbage_collection,
};
pub use calls::{CallHistory, CallHistoryApi, CallService, CallsApi, RedisCalls};
pub use config::{
    AgentsConfig, AttachmentsConfig, CallsConfig, Config, ConfigError, WebPushConfig,
};
pub use contact_requests::ContactPausesApi;
pub use grpc::{
    AccountsApi, DirectoryApi, InternalToken, InternalTokens, MAX_VISIBLE_USERS, MessagingApi,
};
pub use listeners::Listeners;
pub use metrics::{Metrics, SignalFrame};
pub use migrate::{MigrateConfig, migrate};
pub use notify::RedisNotifier;
pub use owners::{AgentOwnersApi, run_request_sweeper};
pub use presence::{
    FixedPresence, OfflinePresence, PresenceRead, PresenceStates, PresenceUnavailable,
    RedisPresence,
};
pub use push_rpc::{PushSubscriptionsApi, WebPushSettings};
pub use scan::{ScanWorker, Scanner, Verdict, WebhookScanner};
pub use server::{init_logging, serve, terminated};
pub use templates::{TemplatesApi, seed_builtins};
