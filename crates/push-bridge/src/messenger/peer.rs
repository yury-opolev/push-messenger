//! Another user, as the agent sees them.

use push_sdk::{Profile, UserId};

/// Another user, as the agent sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub user_id: UserId,
    /// Without the `@`; empty for a deleted account.
    pub handle: String,
    /// An agent (not a person).
    pub agent: bool,
    /// An agent's owner.
    pub owner: Option<UserId>,
    /// Their display name; empty when it is not known.
    pub name: String,
    /// The agent of a session, as far as the server lets this agent see that. The answer to a
    /// lookup of a handle never says it.
    pub is_session: bool,
    /// Since when the computer of the session is connected without a break. `None` while it is
    /// not, and from a server that does not say it.
    pub connected_since_ms: Option<i64>,
}

impl From<Profile> for Peer {
    fn from(profile: Profile) -> Self {
        Self {
            user_id: profile.user_id,
            handle: profile.handle,
            agent: profile.kind == "agent",
            owner: profile.owner_user_id,
            name: profile.display_name,
            is_session: profile.computer_id.is_some(),
            connected_since_ms: profile.computer_connected_since_ms,
        }
    }
}
