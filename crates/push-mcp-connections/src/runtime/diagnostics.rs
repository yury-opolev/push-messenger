//! Typed, content-free connection diagnostics.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod details;
mod policy;
mod types;
pub use details::Details;
pub use types::{Description, ErrorKind, OAuthError, Outcome, RejectedField, Stage};

pub fn connection_hash(connection: &str) -> String {
    format!("{:x}", Sha256::digest(connection.as_bytes()))
}

pub fn span(connection: &str, epoch: u64) -> tracing::Span {
    let connection = connection_hash(connection);
    let connection = connection.as_str();
    let attempt = uuid::Uuid::new_v4();
    tracing::info_span!("connection_attempt", connection, epoch, attempt = %attempt)
}

pub fn emit(stage: Stage, outcome: Outcome, details: Details) {
    if !details.valid_for(stage) {
        return;
    }
    if let Ok(detail) = serde_json::to_string(&details) {
        let stage = stage.as_str();
        let outcome = outcome.as_str();
        let detail = detail.as_str();
        tracing::info!(event = "tray_diagnostic", stage, outcome, detail);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub connection: String,
    pub epoch: u64,
    pub attempt: uuid::Uuid,
}

impl Attempt {
    pub fn valid(&self) -> bool {
        self.connection.len() == 64
            && self
                .connection
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub timestamp: u64,
    pub identity: Attempt,
    pub stage: Stage,
    pub outcome: Outcome,
    pub detail: Details,
}

impl Record {
    pub fn valid(&self) -> bool {
        self.identity.valid() && self.detail.valid_for(self.stage)
    }
}

pub use super::store::diagnostics::PrivateDirectory;
