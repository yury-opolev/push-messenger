//! The owner hears how many texts of contacts were lost: at most once an hour, in one
//! note, and also after a restart. The note never quotes a text.

use std::time::Duration;

use push_sdk::{ConnectionState, InboundPolicy, UserId};
use uuid::Uuid;

use super::ContactDone;
use crate::core::{Core, Internal};
use crate::messenger::{Messenger, Peer};

const TOLD_EVERY: Duration = Duration::from_secs(3_600);
/// The senders named in one note; the rest are "others".
const NAMED: usize = 20;

/// The texts of one note.
pub(in crate::core) struct Lost {
    /// Each sender with their number of texts, those with the most first.
    senders: Vec<(UserId, usize)>,
    others: usize,
    peers: Vec<Peer>,
}

impl<M: Messenger> Core<M> {
    /// Asks who wrote the lost texts when the owner may hear of them now.
    pub(in crate::core) fn tell_lost(&mut self) {
        let state = self.state.get().unhandled;
        let now = self.clock.now_ms();
        let every = i64::try_from(TOLD_EVERY.as_millis()).unwrap_or(i64::MAX);
        let quiet = state
            .told_at_ms
            .is_some_and(|told| (0..every).contains(&(now - told)));
        let away = self
            .connection
            .is_some_and(|connection| connection != ConnectionState::Connected);
        if state.lost.is_empty() || quiet || away {
            return;
        }
        let nobody = self.inbound == InboundPolicy::OwnerOnly;
        self.save(|state| {
            state.unhandled.lost.clear();
            if !nobody {
                state.unhandled.told_at_ms = Some(now);
            }
        });
        // The policy keeps every contact out: none of their texts was meant to arrive.
        if nobody {
            return;
        }
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let mut lost = Lost::of(state.lost);
            let users = lost.senders.iter().map(|(user, _)| *user).collect();
            let asked = async { messenger.peers(users).await.unwrap_or_default() };
            lost.peers = tokio::select! {
                () = internal.closed() => return,
                peers = asked => peers,
            };
            let _ = internal.send(Internal::Contact(ContactDone::Named(lost)));
        });
    }

    pub(super) fn lost_named(&mut self, lost: &Lost) {
        let mut others = lost.others;
        let mut parts = Vec::new();
        for (user, count) in &lost.senders {
            match lost.peers.iter().find(|peer| peer.user_id == *user) {
                Some(peer) if !self.inbound_allows(Some(peer)) => {}
                Some(peer) if !peer.handle.is_empty() => {
                    parts.push(format!("{count} from @{}", peer.handle));
                }
                _ => others += count,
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
             or in what kind of chat, or too many texts waited. Ask them to write again.",
            self.name,
            parts.join(", ")
        ));
    }
}

impl Lost {
    fn of(counts: std::collections::BTreeMap<String, usize>) -> Self {
        let mut others = 0;
        let mut senders = Vec::new();
        for (sender, count) in counts {
            match Uuid::parse_str(&sender) {
                Ok(user) => senders.push((UserId(user), count)),
                Err(_) => others += count,
            }
        }
        senders.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let rest = senders.split_off(NAMED.min(senders.len()));
        others += rest.iter().map(|(_, count)| count).sum::<usize>();
        Self {
            senders,
            others,
            peers: Vec::new(),
        }
    }
}
