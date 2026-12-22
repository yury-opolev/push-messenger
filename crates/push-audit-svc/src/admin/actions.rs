//! What the admin listener can do, behind a trait: the routes check who calls and what they
//! ask, and the service does the work. So the routes are tested without a trail.

use async_trait::async_trait;
use push_audit::record::{Day, Timestamp};
use serde::Serialize;

use super::erasure::ErasureInput;
use super::request::{ExportInput, LoadInput};
use crate::access::AdminActor;
use crate::erasure::request::Erased;
use crate::export::run::Finished;
use crate::hot::rehydrate::{Skipped, TooLarge};
use crate::status::Status;

/// Why an action was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    #[error("the target is not under an allowed export target")]
    TargetNotAllowed,
    #[error("only local directories and Azure Blob targets are supported")]
    TargetUnsupported,
    #[error("the target is not a valid directory or blob URL")]
    TargetMalformed,
    #[error("the hot store is off, so there is nothing to load days into")]
    HotOff,
    #[error(transparent)]
    LoadTooLarge(#[from] TooLarge),
    #[error("too many exports or loads are running; try again")]
    Busy,
    #[error("erasure is off: set audit.erasure to cryptoShred to erase an account")]
    ErasureOff,
    #[error("a legal hold is on, so no account is erased")]
    LegalHold,
    /// The trail cannot do it now: a store is down, or the access cannot be recorded.
    #[error("{0}")]
    Unavailable(String),
}

/// A published export and where it went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportDone {
    pub target: String,
    #[serde(flatten)]
    pub finished: Finished,
}

/// A day that a load put into the hot store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LoadedReport {
    pub day: Day,
    pub records: u64,
    /// When the keeper drops the day. `None` for a day in the keeper's window, which stays.
    pub expires_at: Option<Timestamp>,
}

/// A loan that was held already, and the end that counts now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ExtendedReport {
    pub day: Day,
    pub expires_at: Timestamp,
}

/// What a load did. `expires_at` is the end the load asked for. A loan that is held already
/// keeps a later end, so each day states the end that counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LoadDone {
    pub loaded: Vec<LoadedReport>,
    pub extended: Vec<ExtendedReport>,
    pub skipped: Vec<Skipped>,
    /// Days that another loader held: ask again.
    pub busy: Vec<Day>,
    pub expires_at: Timestamp,
}

#[async_trait]
pub trait AdminActions: Send + Sync {
    /// The status of the trail. The access is recorded before the answer is given.
    async fn status(&self, actor: &AdminActor) -> Result<Status, ActionError>;

    /// Loads finalized days back into the hot store for a time. The access is recorded
    /// before any day is loaded.
    async fn load(&self, actor: &AdminActor, input: LoadInput) -> Result<LoadDone, ActionError>;

    /// Exports the trail into a package at the target.
    async fn export(
        &self,
        actor: &AdminActor,
        input: ExportInput,
    ) -> Result<ExportDone, ActionError>;

    /// Destroys the data keys of an account. The access is recorded before any key goes. A
    /// trail that does not crypto-shred refuses.
    async fn erase(&self, _: &AdminActor, _: ErasureInput) -> Result<Erased, ActionError> {
        Err(ActionError::ErasureOff)
    }
}

#[cfg(test)]
mod tests;
