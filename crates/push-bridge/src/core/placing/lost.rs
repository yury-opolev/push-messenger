//! The owner hears how many texts of contacts were lost: at most once an hour, in one
//! note, and also after a restart. The note never quotes a text. It names accepted
//! contacts; everybody else is a number.

use std::time::Duration;

use push_sdk::{ConnectionState, ContactState, InboundPolicy, UserId};
use uuid::Uuid;

use super::ContactDone;
use crate::core::{Core, Internal};
use crate::messenger::{Messenger, Peer};

const TOLD_EVERY: Duration = Duration::from_secs(3_600);
/// The most senders looked up for one note.
const NAMED: usize = 20;

/// How many texts were lost, with their sender when that is an accepted contact.
pub(in crate::core) type Lost = Vec<(Option<Peer>, usize)>;

impl<M: Messenger> Core<M> {
    /// Asks who wrote the lost texts when the owner may hear of them now.
    pub(in crate::core) fn tell_lost(&mut self) {
        let state = self.state.get().unhandled;
        let now = self.clock.now_ms();
        let every = i64::try_from(TOLD_EVERY.as_millis()).unwrap_or(i64::MAX);
        let is_quiet = state
            .told_at_ms
            .is_some_and(|told| (0..every).contains(&(now - told)));
        let is_away = self
            .connection
            .is_some_and(|connection| connection != ConnectionState::Connected);
        if state.lost.is_empty() || is_quiet || is_away {
            return;
        }
        // The policy keeps every contact out: none of their texts was meant to arrive.
        let is_told = self.intake.messages != InboundPolicy::OwnerOnly;
        // Told only once it is marked: else each tick would tell it again.
        if !self.mark_lost_as_told(is_told.then_some(now)) || !is_told {
            return;
        }
        let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
        tokio::spawn(async move {
            let named = async {
                let mut lost = Lost::new();
                for (index, (sender, count)) in state.lost.into_iter().enumerate() {
                    let is_asked = index < NAMED;
                    let user = Uuid::parse_str(&sender).ok().filter(|_| is_asked);
                    let peer = match user {
                        Some(user) => accepted(messenger.as_ref(), UserId(user)).await,
                        None => None,
                    };
                    lost.push((peer, count));
                }
                lost
            };
            tokio::select! {
                () = internal.closed() => {}
                lost = named => {
                    let _ = internal.send(Internal::Contact(ContactDone::Named(lost)));
                }
            }
        });
    }

    /// Takes the lost texts out of `state.json`; whether that worked. `told_at_ms` is set
    /// when the owner is about to hear of them.
    fn mark_lost_as_told(&mut self, told_at_ms: Option<i64>) -> bool {
        let written = self.state.update(|state| {
            state.unhandled.lost.clear();
            if told_at_ms.is_some() {
                state.unhandled.told_at_ms = told_at_ms;
            }
        });
        let is_failing = written.is_err();
        if is_failing && !self.contacts.waiting.is_telling_failing {
            tracing::warn!(event = "state_save_failed");
        }
        self.contacts.waiting.is_telling_failing = is_failing;
        !is_failing
    }

    pub(super) fn lost_named(&mut self, lost: Lost) {
        let mut others = 0;
        let mut parts = Vec::new();
        for (peer, count) in lost {
            match peer {
                Some(peer) if self.inbound_allows(Some(&peer)) => {
                    parts.push(format!("{count} from @{}", peer.handle));
                }
                Some(_) => {}
                None => others += count,
            }
        }
        if others > 0 {
            parts.push(format!("{others} from others"));
        }
        if parts.is_empty() {
            return;
        }
        self.reply(&format!(
            "Texts that did not reach {}: {}. The agent could not find out in time who wrote \
             or in what kind of chat, too many texts waited, or {} worked without your \
             approval. Ask them to write again. If approvals are off, end that first: /status \
             says how.",
            self.name,
            parts.join(", "),
            self.name
        ));
    }
}

/// The profile of `user` when they are an accepted contact.
pub(in crate::core) async fn accepted<M: Messenger>(messenger: &M, user: UserId) -> Option<Peer> {
    if messenger.contact_state(user).await != Ok(ContactState::Accepted) {
        return None;
    }
    let peers = messenger.peers(vec![user]).await.ok()?;
    let mut peers = peers.into_iter();
    peers.find(|peer| peer.user_id == user && !peer.handle.is_empty())
}
