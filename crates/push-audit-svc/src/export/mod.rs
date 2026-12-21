//! Exporting the trail: which store answers for each day, what the package holds, and where it
//! may be written (docs/audit-trail.md, "Admin access").

pub mod attachments;
pub mod copies;
pub mod facts;
pub mod package;
pub mod plan;
pub mod rehydrating;
pub mod report;
pub mod retained;
pub mod run;
pub mod source;
pub mod sweep;
pub mod target;

use crate::access::AccessError;
use crate::archive::ArchiveError;
use crate::sink::SinkError;

/// Why an export stopped. A package that was started is deleted, and nothing is published.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("the export package cannot be written: {0}")]
    Package(#[from] SinkError),
    #[error("a record line cannot be read: {0}")]
    Unreadable(String),
    #[error(transparent)]
    Access(#[from] AccessError),
    #[error("the export package cannot be described: {0}")]
    Describe(#[from] serde_json::Error),
}
