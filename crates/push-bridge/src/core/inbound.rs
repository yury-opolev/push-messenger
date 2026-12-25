//! Who besides the owner reaches the backend (spec 2026-11-09 proactive agents §4, §7.2):
//! the owner's inbound policy, read at start-up and after each reconnect and changed live
//! by `AgentSettingsEvent`, and the profiles of those who write (an agent, and whose),
//! kept as the relationships are.

use std::collections::HashMap;
use std::path::PathBuf;

use push_sdk::{AgentSettings, ClientMsgId, ContactState, InboundPolicy, SdkError, UserId};
use tokio::time::Instant;

use super::contacts::CONTACT_FRESH;
use super::{Core, Internal};
use crate::backend::ContactId;
use crate::messenger::{Messenger, Peer};

/// What the owner's settings let reach the backend besides the owner's own texts.
#[derive(Debug, Clone)]
pub(super) struct Intake {
    /// Which accepted contacts reach the backend.
    pub(super) messages: InboundPolicy,
    /// Which accepted contacts' files reach it (as far as `messages` lets them in).
    pub(super) files: InboundPolicy,
    /// The messages with files the agent sent, whose refusal by the server is told.
    pub(super) sent_files: HashMap<ClientMsgId, PathBuf>,
    /// What came of agent messages not (yet) known to carry a file, for a short while: the
    /// outcome of a queued file can arrive before the action that queued it is finished.
    early: HashMap<ClientMsgId, (Early, i64)>,
}

/// How an agent message ended before it was known to carry a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Early {
    Stored,
    /// Refused by the server for good.
    Failed(SdkError),
}

/// How long an early outcome is kept, and how many.
const EARLY_KEPT_MS: i64 = 30_000;
const EARLY_MAX: usize = 64;

impl Intake {
    /// Keeps the outcome of message `id`, as of `now_ms`.
    pub(super) fn early(&mut self, id: ClientMsgId, what: Early, now_ms: i64) {
        self.early
            .retain(|_, (_, at)| now_ms.saturating_sub(*at) < EARLY_KEPT_MS);
        if self.early.len() >= EARLY_MAX {
            self.early.clear();
        }
        self.early.insert(id, (what, now_ms));
    }

    /// The outcome kept for message `id`, once.
    pub(super) fn take_early(&mut self, id: ClientMsgId) -> Option<Early> {
        self.early.remove(&id).map(|(what, _)| what)
    }
}

impl Default for Intake {
    fn default() -> Self {
        Self {
            messages: InboundPolicy::OwnerOnly,
            files: InboundPolicy::OwnerOnly,
            sent_files: HashMap::new(),
            early: HashMap::new(),
        }
    }
}

impl<M: Messenger> Core<M> {
    /// Reads the agent's settings and its own audit status at start-up; without the
    /// settings (an older server) the policy stays `owner_only`.
    /// Then reads the texts an earlier run left.
    pub(super) async fn load_settings(&mut self) {
        self.load_audit();
        self.sweep_staging();
        let result = self.messenger.agent_settings().await;
        self.settings_read(result);
        self.load_reads();
        self.take_up_left();
    }

    /// Reads the agent's settings again in the background (after a reconnect).
    pub(super) fn refresh_settings(&self) {
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = messenger.agent_settings().await;
            let _ = internal.send(Internal::Settings { result });
        });
    }

    /// The agent's settings as read; a failure keeps the policy known so far.
    pub(super) fn settings_read(&mut self, result: Result<AgentSettings, SdkError>) {
        match result {
            Ok(settings) => self.settings_changed(settings),
            Err(error) => tracing::warn!(
                event = "agent_settings_failed",
                code = error.code(),
                inbound = self.intake.messages.as_str()
            ),
        }
    }

    /// The owner's settings, read or reported: the inbound policy applies at once.
    pub(super) fn settings_changed(&mut self, settings: AgentSettings) {
        if settings.inbound != self.intake.messages {
            tracing::info!(event = "inbound_policy", policy = settings.inbound.as_str());
        }
        if settings.files != self.intake.files {
            tracing::info!(event = "files_policy", policy = settings.files.as_str());
        }
        self.intake.messages = settings.inbound;
        self.intake.files = settings.files;
        self.contacts.is_policy_known = true;
        self.note_outsiders();
    }

    /// Whether the inbound policy lets `peer`, an accepted contact, reach the backend.
    pub(super) fn inbound_allows(&self, peer: Option<&Peer>) -> bool {
        self.allows(self.intake.messages, peer)
    }

    /// Whether the files policy lets peer, an accepted contact the inbound policy lets in,
    /// send files to the backend.
    pub(super) fn files_allow(&self, peer: Option<&Peer>) -> bool {
        self.allows(self.intake.files, peer)
    }

    fn allows(&self, policy: InboundPolicy, peer: Option<&Peer>) -> bool {
        match policy {
            InboundPolicy::OwnerOnly => false,
            InboundPolicy::OwnerAgents => peer.is_some_and(|peer| self.is_own_agent(peer)),
            InboundPolicy::Contacts => true,
        }
    }

    /// Whether `peer` is an agent of this agent's owner.
    pub(super) fn is_own_agent(&self, peer: &Peer) -> bool {
        peer.agent && peer.owner == Some(self.owner)
    }

    /// Whether `contact` is an accepted contact, an agent of this agent's owner, and let in by
    /// the inbound policy, all of it now. What the server does not say counts as no.
    pub(super) async fn confirms_own_agent(&mut self, contact: &ContactId) -> bool {
        let Some((user, _)) = self.contact_of(contact) else {
            return false;
        };
        let state = match self.contacts.fresh_state(user) {
            Some((state, _)) => Some(state),
            None => self.messenger.contact_state(user).await.ok(),
        };
        let peer = self.current_peer(user).await.ok().flatten();
        let is_own = peer.as_ref().is_some_and(|peer| self.is_own_agent(peer));
        let is_confirmed =
            is_own && state == Some(ContactState::Accepted) && self.inbound_allows(peer.as_ref());
        tracing::info!(event = "own_agent_turn", is_confirmed);
        is_confirmed
    }

    /// `user`'s profile (`None` when the agent may not see it), kept for a while. When it
    /// cannot be read, the last one known, however old.
    pub(super) async fn peer(&mut self, user: UserId) -> Option<Peer> {
        match self.current_peer(user).await {
            Ok(peer) => peer,
            Err(_) => self.known_peer(user).cloned(),
        }
    }

    /// `user`'s profile, read a short while ago at most.
    async fn current_peer(&mut self, user: UserId) -> Result<Option<Peer>, SdkError> {
        let now = Instant::now();
        if let Some((peer, at)) = self.contacts.peers.get(&user)
            && now.saturating_duration_since(*at) < CONTACT_FRESH
        {
            return Ok(peer.clone());
        }
        let peer = match self.messenger.peers(vec![user]).await {
            Ok(peers) => peers.into_iter().find(|peer| peer.user_id == user),
            Err(error) => {
                tracing::warn!(event = "profile_failed", code = error.code());
                return Err(error);
            }
        };
        self.contacts.peers.insert(user, (peer.clone(), now));
        Ok(peer)
    }

    /// `user`'s profile as last read, however old.
    pub(super) fn known_peer(&self, user: UserId) -> Option<&Peer> {
        self.contacts
            .peers
            .get(&user)
            .and_then(|(peer, _)| peer.as_ref())
    }

    /// `user` is an agent, as last read.
    pub(super) fn is_agent(&self, user: UserId) -> bool {
        self.known_peer(user).is_some_and(|peer| peer.agent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_early_outcome_is_kept_once_for_a_while_and_in_small_number() {
        let mut intake = Intake::default();
        let (a, b) = (ClientMsgId::new(), ClientMsgId::new());
        intake.early(a, Early::Failed(SdkError::Offline), 0);
        intake.early(b, Early::Stored, 10_000);
        assert_eq!(intake.take_early(a), Some(Early::Failed(SdkError::Offline)));
        assert_eq!(intake.take_early(a), None, "once");
        intake.early(a, Early::Stored, 20_000);
        intake.early(ClientMsgId::new(), Early::Stored, 45_000);
        assert_eq!(intake.take_early(b), None, "too old");
        for _ in 0..EARLY_MAX {
            intake.early(ClientMsgId::new(), Early::Stored, 45_000);
        }
        assert_eq!(intake.take_early(a), None, "the cap clears it");
        assert!(intake.early.len() <= EARLY_MAX);
    }
}
