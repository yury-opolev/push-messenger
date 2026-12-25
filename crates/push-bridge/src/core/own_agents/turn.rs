//! Claude begins with a message of the owner's own agent: is that still what its sender is?
//! The server is asked in the background, so the owner is never held up.

use push_sdk::{ContactState, UserId};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::backend::ContactId;
use crate::core::placing::ContactDone;
use crate::core::{Core, Internal};
use crate::messenger::{Messenger, Peer};

/// What the server said about a sender, with the times it was asked.
pub(in crate::core) struct Checked {
    user: UserId,
    state: Option<(ContactState, Instant)>,
    peer: Option<(Peer, Instant)>,
    confirm: oneshot::Sender<bool>,
}

impl<M: Messenger> Core<M> {
    /// Finds out about `contact` and answers `confirm`. Dropped without a word when nobody
    /// knows the contact, which counts as no.
    pub(in crate::core) fn check_own_agent(
        &self,
        contact: &ContactId,
        confirm: oneshot::Sender<bool>,
    ) {
        let Some((user, _)) = self.contact_of(contact) else {
            return;
        };
        let known_state = self.contacts.fresh_state(user);
        let known_peer = self.contacts.fresh_peer_of(user);
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let asked_at = Instant::now();
            let state = async {
                match known_state {
                    Some(known) => Some(known),
                    None => {
                        let state = messenger.contact_state(user).await.ok()?;
                        Some((state, asked_at))
                    }
                }
            };
            let peer = async {
                match known_peer {
                    Some(known) => Some(known),
                    None => {
                        let peers = messenger.peers(vec![user]).await.ok()?;
                        let peer = peers.into_iter().find(|peer| peer.user_id == user)?;
                        Some((peer, asked_at))
                    }
                }
            };
            let (state, peer) = tokio::join!(state, peer);
            let checked = Checked {
                user,
                state,
                peer,
                confirm,
            };
            let _ = internal.send(Internal::Contact(ContactDone::OwnAgentChecked(checked)));
        });
    }

    /// Yes only for an accepted contact that is an agent of this agent's owner and is let in
    /// by the policy, all of it now. A change that came meanwhile counts.
    pub(in crate::core) fn own_agent_checked(&mut self, checked: Checked) {
        let Checked {
            user,
            state,
            peer,
            confirm,
        } = checked;
        if let Some((state, asked_at)) = state {
            self.contacts.learn_state(user, state, asked_at);
        }
        if let Some((peer, asked_at)) = &peer {
            self.contacts.learn_peer(peer, *asked_at);
        }
        let state = self.contacts.fresh_state(user).map(|(state, _)| state);
        let peer = self.contacts.fresh_peer_of(user).map(|(peer, _)| peer);
        let is_own = peer.as_ref().is_some_and(|peer| self.is_own_agent(peer));
        let is_confirmed =
            is_own && state == Some(ContactState::Accepted) && self.inbound_allows(peer.as_ref());
        // Nobody listens any more when the answer took too long.
        let in_time = confirm.send(is_confirmed).is_ok();
        tracing::info!(event = "own_agent_turn", is_confirmed, in_time);
    }
}
