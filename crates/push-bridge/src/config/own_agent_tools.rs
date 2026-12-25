//! Who decides about Claude's tools while it works on a message of the owner's own agent.

use serde::{Deserialize, Serialize};

/// Chosen on this computer only, and read when the session starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnAgentTools {
    /// The owner is asked for each tool that is not harmless.
    #[default]
    Ask,
    /// The session's own permission rules decide, as for the owner's work.
    Session,
}

impl OwnAgentTools {
    pub(super) fn is_ask(&self) -> bool {
        *self == Self::Ask
    }

    /// For the owner's `/status`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Ask => "you are asked for each tool (ask)",
            Self::Session => "the session's own permission rules decide (session)",
        }
    }
}
