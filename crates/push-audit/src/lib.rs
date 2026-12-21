//! The audit trail of push-messenger.
//!
//! This crate holds the deployment configuration of the trail and its record model. It also
//! holds the canonical encoding, the hash chain, the daily manifests, the verifier and redaction.
//! See `docs/audit-trail.md`.

/// Converts a type to and from its text form, so serde can use `try_from` and `into` `String`.
macro_rules! string_form {
    ($name:ident) => {
        impl TryFrom<String> for $name {
            type Error = <$name as std::str::FromStr>::Err;

            fn try_from(text: String) -> Result<Self, Self::Error> {
                text.parse()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.to_string()
            }
        }
    };
}

mod canonical;
mod chain;
mod choices;
mod config;
mod display;
mod hash;
mod label;
mod manifest;
pub mod record;
mod redact;
pub mod retention;
mod stream;
mod strict;
mod validate;
mod verify;
mod version;
mod withheld;

pub use canonical::{Bytes, CanonicalError, canonical_json};
pub use chain::{ChainEnd, ChainWriter, ChainedLine, ChainedRecord, Segment, decode_line};
pub use choices::{
    ArchiveFormat, AttachmentMode, BlobProvider, Content, Erasure, EventFamily, ExportSinkType,
    HotBackend, OptOutRule, PostgresAuth, Scope, SinkFailure, SinkType, TablesAuth, TablesProvider,
};
pub use config::{
    AuditConfig, Buffer, CONFIG_FILE_VARIABLE, ConfigError, ExportSink, Exports, Hot, HotPostgres,
    HotTables, OptOut, PrimarySink, Quota, Retention, Sink, Tiering,
};
pub use display::Redacted;
pub use hash::{Hash, HashError};
pub use label::Label;
pub use manifest::{Manifest, ManifestObject};
pub use redact::{Arguments, Destination, REDACTED, Refusal, check_text, check_value};
pub use stream::{ChainCheck, DayCheck};
pub use strict::parse_strict;
pub use validate::{MAX_DAYS_OR_GB, MAX_RECORDS};
pub use verify::{
    ArchiveDay, ArchiveObject, Assurance, ExpectedRange, Problem, Verification, WithheldLine,
    verify_day, verify_days, verify_export_day, verify_export_lines, verify_lines,
};
pub use version::ConfigVersion;
pub use withheld::{Withheld, WithholdError, withhold};
