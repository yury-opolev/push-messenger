//! Which agent the bridge reaches.

use serde::{Deserialize, Serialize};

use crate::backend::PermissionMode;

/// The agent backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum BackendKind {
    #[default]
    Coda,
    /// The echo test agent ([`crate::echo`]).
    Echo,
    /// A Claude Code session in a terminal ([`crate::claude`]).
    Claude,
}

impl TryFrom<String> for BackendKind {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match name.as_str() {
            "coda" => Ok(Self::Coda),
            "echo" => Ok(Self::Echo),
            "claude" => Ok(Self::Claude),
            _ => Err(format!(
                "unknown backend \"{name}\": the backends are \"coda\", \"claude\" and \"echo\""
            )),
        }
    }
}

impl From<BackendKind> for String {
    fn from(kind: BackendKind) -> Self {
        let name = match kind {
            BackendKind::Coda => "coda",
            BackendKind::Echo => "echo",
            BackendKind::Claude => "claude",
        };
        name.to_owned()
    }
}

impl BackendKind {
    /// Only Coda may start its sessions without approvals: the others do not take the mode.
    pub(super) fn refuses(self, default_mode: PermissionMode) -> bool {
        default_mode == PermissionMode::BypassPermissions && self != Self::Coda
    }
}
