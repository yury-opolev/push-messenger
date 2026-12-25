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
    /// The server has said whose texts the owner lets in.
    pub(super) is_policy_known: bool,
    /// A session could not be noted as holding outsiders' texts: until the bridge starts
    /// again, each session counts as one.
    pub(super) is_outsider_unsaved: bool,
    /// The messages to other agents that may need no card.
    pub(super) checks: super::own_agents::Checks,
    /// The agent's messages the server has not decided on, to anybody.
    pub(super) sends: super::agent_sends::AgentSends,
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
            is_policy_known: false,
            is_outsider_unsaved: false,
            checks: super::own_agents::Checks::default(),
            sends: super::agent_sends::AgentSends::default(),
        }
    }
}

impl Contacts {
    /// The server's word on `user`, and when it was learned; `None` when it is out of date.
    pub(super) fn fresh_state(&self, user: UserId) -> Option<(ContactState, Instant)> {
        let known = self.states.get(&user).copied();
        known.filter(|(_, at)| at.elapsed() < CONTACT_FRESH)
    }

    /// The user with `handle` and when that was read, if it was lately.
    pub(super) fn fresh_peer_named(&self, handle: &str) -> Option<(Peer, Instant)> {
        let known = self.peers.values();
        let named = known.filter_map(|(peer, at)| Some((peer.as_ref()?, *at)));
        named
            .filter(|(peer, at)| {
                at.elapsed() < CONTACT_FRESH && peer.handle.eq_ignore_ascii_case(handle)
            })
            .max_by_key(|(_, at)| *at)
            .map(|(peer, at)| (peer.clone(), at))
    }

    /// The profile of `user` and when it was read, if it was lately and is not hidden.
    pub(super) fn fresh_peer_of(&self, user: UserId) -> Option<(Peer, Instant)> {
        let (peer, at) = self.peers.get(&user)?;
        let peer = peer.as_ref().filter(|_| at.elapsed() < CONTACT_FRESH)?;
        Some((peer.clone(), *at))
    }

    /// The profile as asked for at `at`, unless a later one came meanwhile.
    pub(super) fn learn_peer(&mut self, peer: &Peer, at: Instant) {
        let known = self.peers.get(&peer.user_id);
        if known.is_none_or(|(_, known_at)| *known_at < at) {
            self.peers.insert(peer.user_id, (Some(peer.clone()), at));
        }
    }

    /// The relationship as asked at `at`, unless a later word came meanwhile.
    pub(super) fn learn_state(&mut self, user: UserId, state: ContactState, at: Instant) {
        let known = self.states.entry(user).or_insert((state, at));
        if known.1 <= at {
            *known = (state, at);
        }
    }
}
