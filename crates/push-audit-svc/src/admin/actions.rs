//! What the admin listener can do, behind a trait: the routes check who calls and what they
//! ask, and the service does the work. So the routes are tested without a trail.

use async_trait::async_trait;
use serde::Serialize;

use super::request::ExportInput;
use crate::access::AdminActor;
use crate::export::run::Finished;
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
    #[error("too many exports are running; try again")]
    Busy,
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

#[async_trait]
pub trait AdminActions: Send + Sync {
    /// The status of the trail. The access is recorded before the answer is given.
    async fn status(&self, actor: &AdminActor) -> Result<Status, ActionError>;

    /// Exports the trail into a package at the target.
    async fn export(
        &self,
        actor: &AdminActor,
        input: ExportInput,
    ) -> Result<ExportDone, ActionError>;
}
