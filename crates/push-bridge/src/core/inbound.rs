//! Who besides the owner reaches the backend (spec 2026-11-09 proactive agents §4, §7.2):
//! the owner's inbound policy, read at start-up and after each reconnect and changed live
//! by `AgentSettingsEvent`, and the profiles of those who write (an agent, and whose),
//! kept as the relationships are.

use std::collections::HashMap;
use std::path::PathBuf;

use push_sdk::{AgentSettings, ClientMsgId, InboundPolicy, SdkError, UserId};
use tokio::time::Instant;

use super::contacts::CONTACT_FRESH;
use super::{Core, Internal};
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
}

impl Default for Intake {
    fn default() -> Self {
        Self {
            messages: InboundPolicy::OwnerOnly,
            files: InboundPolicy::OwnerOnly,
            sent_files: HashMap::new(),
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
            InboundPolicy::OwnerAgents => {
                peer.is_some_and(|peer| peer.agent && peer.owner == Some(self.owner))
            }
            InboundPolicy::Contacts => true,
        }
    }

    /// `user`'s profile (`None` when the agent may not see it), kept for a while.
    pub(super) async fn peer(&mut self, user: UserId) -> Option<Peer> {
        let now = Instant::now();
        if let Some((peer, at)) = self.contacts.peers.get(&user)
            && now.saturating_duration_since(*at) < CONTACT_FRESH
        {
            return peer.clone();
        }
        let peer = match self.messenger.peers(vec![user]).await {
            Ok(peers) => peers.into_iter().find(|peer| peer.user_id == user),
            Err(error) => {
                tracing::warn!(event = "profile_failed", code = error.code());
                return self.known_peer(user).cloned();
            }
        };
        self.contacts.peers.insert(user, (peer.clone(), now));
        peer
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
