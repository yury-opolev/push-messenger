//! What the core knows about the agent's contacts.

use push_sdk::{ActivityState, ContactState, ConversationId, UserId};
use tokio::time::Instant;

use super::contacts::{CONTACT_FRESH, ContactRequest, NOTICE};
use crate::messenger::Peer;

/// What the core knows about the agent's contacts.
pub(super) struct Contacts {
    /// Each user's relationship and when it was learned.
    pub(super) states: std::collections::HashMap<UserId, (ContactState, Instant)>,
    /// Each user's profile (`None` when hidden) and when it was read.
    pub(super) peers: std::collections::HashMap<UserId, (Option<Peer>, Instant)>,
    /// Each contact's direct conversation with the agent.
    pub(super) conversations: std::collections::HashMap<UserId, ConversationId>,
    /// Their texts that wait (see [`super::placing`]).
    pub(super) waiting: super::placing::Waiting,
    /// The contacts' open questions, oldest first.
    pub(super) open: Vec<ContactRequest>,
    /// The activity shown in each contact's conversation (not idle), and when it was sent.
    pub(super) activity:
        std::collections::HashMap<ConversationId, (ActivityState, Option<String>, Instant)>,
    /// That chats are visible to the owner, with the owner's name.
    pub(super) notice: String,
    /// The contacts told the notice in this session.
    pub(super) noticed: std::collections::HashSet<UserId>,
    /// The messages to other agents that may need no card.
    pub(super) checks: super::own_agents::Checks,
}

impl Default for Contacts {
    fn default() -> Self {
        Self {
            states: std::collections::HashMap::new(),
            peers: std::collections::HashMap::new(),
            conversations: std::collections::HashMap::new(),
            waiting: super::placing::Waiting::default(),
            open: Vec::new(),
            activity: std::collections::HashMap::new(),
            notice: NOTICE.to_owned(),
            noticed: std::collections::HashSet::new(),
            checks: super::own_agents::Checks::default(),
        }
    }
}

impl Contacts {
    /// The server's word on `user`, and when it was learned; `None` when it is out of date.
    pub(super) fn fresh_state(&self, user: UserId) -> Option<(ContactState, Instant)> {
        let known = self.states.get(&user).copied();
        known.filter(|(_, at)| at.elapsed() < CONTACT_FRESH)
    }

    /// The user with `handle`, if their profile was read lately.
    pub(super) fn fresh_peer_named(&self, handle: &str) -> Option<Peer> {
        let fresh = self
            .peers
            .values()
            .filter(|(_, at)| at.elapsed() < CONTACT_FRESH);
        let mut peers = fresh.filter_map(|(peer, _)| peer.as_ref());
        let named = peers.find(|peer| peer.handle.eq_ignore_ascii_case(handle));
        named.cloned()
    }

    /// The relationship as asked at `at`, unless a later word came meanwhile.
    pub(super) fn learn_state(&mut self, user: UserId, state: ContactState, at: Instant) {
        let known = self.states.entry(user).or_insert((state, at));
        if known.1 <= at {
            *known = (state, at);
        }
    }
}
