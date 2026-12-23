//! Whether texts of outsiders may be in the backend's session: of people other than the
//! owner, or of others' agents. An outsider can ask the agent to write to the owner's
//! other agents, so the owner is asked then (see [`super::own_agents`]).
//!
//! It is noted for each session, and kept over a restart, because a session keeps its
//! texts. Whether an outsider really wrote is not looked at: that they could is enough.

use push_sdk::{InboundPolicy, UserId};

use super::Core;
use crate::backend::PermissionMode;
use crate::messenger::Messenger;

impl<M: Messenger> Core<M> {
    /// Notes the current session if every contact may write to it. Called when a session,
    /// the policy or the permission mode is new. In bypass no outsider can write.
    pub(super) fn note_outsiders(&mut self) {
        let is_open = self.approvals.mode != PermissionMode::BypassPermissions;
        if is_open && self.intake.messages == InboundPolicy::Contacts {
            self.outsider_in_session();
        }
    }

    /// A text of `user`, a contact, goes to the session. Whom the agent calls may be an
    /// outsider under every policy.
    pub(super) fn note_contact(&mut self, user: UserId) {
        let peer = self.known_peer(user);
        if !peer.is_some_and(|peer| self.is_own_agent(peer)) {
            self.outsider_in_session();
        }
    }

    /// The session `fork` holds what the current one does. `is_outdated`: it is of another
    /// session, nobody knows which.
    pub(super) fn note_fork(&mut self, fork: &str, is_outdated: bool) {
        if is_outdated || self.session_may_hold_outsiders() {
            self.outsider_in(fork.to_owned());
        }
    }

    /// Whether an outsider's text may be in the current session, or may come. Not known
    /// counts as yes.
    pub(super) fn may_hear_outsiders(&self) -> bool {
        !self.contacts.is_policy_known
            || self.intake.messages == InboundPolicy::Contacts
            || self.session_may_hold_outsiders()
    }

    pub(super) fn session_may_hold_outsiders(&self) -> bool {
        let noted = self.state.get().outsider_sessions;
        self.contacts.is_outsider_unsaved
            || self.session.as_ref().is_none_or(|id| noted.contains(id))
    }

    fn outsider_in_session(&mut self) {
        if let Some(session) = self.session.clone() {
            self.outsider_in(session);
        }
    }

    fn outsider_in(&mut self, session: String) {
        if self.state.get().outsider_sessions.contains(&session) {
            return;
        }
        let noted = session.clone();
        self.save(|state| {
            state.outsider_sessions.insert(noted);
        });
        let is_saved = self.state.get().outsider_sessions.contains(&session);
        self.contacts.is_outsider_unsaved |= !is_saved;
    }
}

#[cfg(test)]
mod tests;
