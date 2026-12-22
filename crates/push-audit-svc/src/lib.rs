//! push-audit: the audit trail's sink writer (docs/audit-trail.md).
//!
//! It drains message-svc's audit outbox as the role `push_audit_drain`, chains each record
//! into the open day, and stages the batches as sealed parts. Once a day is over, it writes
//! the day's sealed objects and manifest to the locked archive. Only after the day reads
//! back from there and verifies does it delete the staged parts. The trail has its own key.

pub mod access;
pub mod admin;
pub mod archive;
pub mod attachments;
pub mod cli;
pub mod config;
pub mod drain;
pub mod erasure;
pub mod export;
pub mod forward;
pub mod hot;
mod key_distinct;
mod key_ids;
pub mod keys;
mod ledger_pg;
pub mod ledger_rebuild;
pub mod lifecycle;
pub mod lock_probe;
pub mod metrics;
pub mod quarantine;
pub mod quota;
pub mod retention;
pub mod service;
pub mod sink;
pub mod sink_state;
pub mod status;
pub mod trail;
pub mod trail_notes;

pub use config::{Startup, StartupError};
pub use service::{Pipeline, Settings, cycle, drain_until, drain_with, run, serve};
pub use trail::Trail;
