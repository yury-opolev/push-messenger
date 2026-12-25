//! What a backend tells about itself.

use crate::config::OwnAgentTools;

/// What `/status` shows about the backend; `None` when the backend cannot tell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackendStatus {
    pub model: Option<String>,
    pub version: Option<String>,
    pub running_tasks: Option<usize>,
    /// Who decides about tools for the owner's own agents, where that can be chosen.
    pub own_agent_tools: Option<OwnAgentTools>,
}
