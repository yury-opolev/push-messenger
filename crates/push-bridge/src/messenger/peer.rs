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
}

impl From<Profile> for Peer {
    fn from(profile: Profile) -> Self {
        Self {
            user_id: profile.user_id,
            handle: profile.handle,
            agent: profile.kind == "agent",
            owner: profile.owner_user_id,
        }
    }
}
