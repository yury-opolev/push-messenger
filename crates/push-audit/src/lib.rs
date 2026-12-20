//! The audit trail of push-messenger.
//!
//! This crate holds the deployment configuration of the trail: the `audit:` settings, their
//! validation, their version and the line that the services log at startup.
//! See `docs/audit-trail.md`.

mod choices;
mod config;
mod display;
mod validate;
mod version;

pub use choices::{
    ArchiveFormat, AttachmentMode, BlobProvider, Content, Erasure, EventFamily, ExportSinkType,
    HotBackend, OptOutRule, PostgresAuth, Scope, SinkFailure, SinkType, TablesAuth, TablesProvider,
};
pub use config::{
    AuditConfig, Buffer, CONFIG_FILE_VARIABLE, ConfigError, ExportSink, Exports, Hot, HotPostgres,
    HotTables, OptOut, PrimarySink, Quota, Retention, Sink, Tiering,
};
pub use display::Redacted;
pub use validate::{MAX_DAYS_OR_GB, MAX_RECORDS};
pub use version::ConfigVersion;
