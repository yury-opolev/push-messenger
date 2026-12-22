//! The agent writes to the owner's other agents without a card. The backend says whom a
//! permission request writes to ([`crate::backend::Backend::message_recipient`]); the
//! server says who that is. Only an accepted contact that is an agent of the same owner is
//! written to without asking. In every other case, and when the server does not say so
//! soon, the owner is asked.
//!
//! The server is asked in the background, so the owner is never held up. The request waits
//! here meanwhile, and goes with its turn, session or process as a card does.

use std::collections::HashMap;
use std::time::Duration;

use push_sdk::{ContactState, UserId};
use tokio::time::Instant;

use super::contacts::CONTACT_FRESH;
use super::placing::ContactDone;
use super::recipient::find;
use super::{Core, Internal};
use crate::actions::{Action, Target};
use crate::backend::{Answer, BackendRequest};
use crate::cards::CARD_TIMEOUT;
use crate::messenger::{Messenger, Peer};

/// How long the server may take before the owner is asked.
const SERVER_WAIT: Duration = Duration::from_secs(5);

/// The requests whose recipient is being checked, and the recipients that were.
#[derive(Default)]
pub(super) struct Checks {
    next_id: u64,
    waiting: HashMap<u64, BackendRequest>,
    /// By handle in lower case: whom the next message to it goes to, and since when.
    checked: HashMap<String, (Peer, Instant)>,
}

impl Checks {
    fn add(&mut self, request: BackendRequest) -> u64 {
        self.next_id += 1;
        self.waiting.insert(self.next_id, request);
        self.next_id
    }

    /// The waiting requests are gone: whoever still waits for an answer gets a refusal.
    pub(super) fn drop_waiting(&mut self) {
        self.waiting.clear();
    }
}

/// Whom a message is for, as the server says.
pub(super) struct Recipient {
    handle: String,
    peer: Peer,
    /// The relationship, and when the server was asked; `None`: it did not say.
    contact: Option<(ContactState, Instant)>,
}

type States = HashMap<UserId, (ContactState, Instant)>;

/// Looks `handle` up, unless `peer` is known, and then the relationship, unless one of
/// `states` is fresh.
async fn look_up<M: Messenger + ?Sized>(
    messenger: &M,
    handle: String,
    peer: Option<Peer>,
    states: States,
) -> Option<Recipient> {
    let peer = match peer {
        Some(peer) => peer,
        None => find(messenger, &handle).await.ok()?,
    };
    let known = states.get(&peer.user_id).copied();
    let contact = match known.filter(|(_, at)| at.elapsed() < CONTACT_FRESH) {
        Some(known) => Some(known),
        None => {
            let asked_at = Instant::now();
            let state = messenger.contact_state(peer.user_id).await;
            state.ok().map(|state| (state, asked_at))
        }
    };
    Some(Recipient {
        handle,
        peer,
        contact,
    })
}

impl<M: Messenger> Core<M> {
    /// The backend asks for a permission or an answer.
    pub(super) async fn open_request(&mut self, request: BackendRequest) {
        match self.backend.message_recipient(&request.kind) {
            Some(handle) => self.check_recipient(handle, request),
            None => self.ask_owner(request).await,
        }
    }

    fn check_recipient(&mut self, handle: String, request: BackendRequest) {
        let peer = self.contacts.fresh_peer_named(&handle);
        let states = self.contacts.states.clone();
        let id = self.contacts.checks.add(request);
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let asked = look_up(messenger.as_ref(), handle, peer, states);
            let found = tokio::time::timeout(SERVER_WAIT, asked).await;
            let recipient = found.ok().flatten();
            let done = ContactDone::RecipientChecked { id, recipient };
            let _ = internal.send(Internal::Contact(done));
        });
    }

    /// Answers the request `id`, or asks the owner; nothing when it is gone.
    pub(super) async fn recipient_checked(&mut self, id: u64, recipient: Option<Recipient>) {
        let Some(request) = self.contacts.checks.waiting.remove(&id) else {
            return;
        };
        if request.responder.is_withdrawn() {
            return;
        }
        let needs_no_card = recipient.is_some_and(|recipient| self.learn_recipient(recipient));
        if !needs_no_card {
            return self.ask_owner(request).await;
        }
        tracing::info!(event = "own_agent_message_allowed");
        // The trail gets the message, not a permission: nobody was asked, and the server
        // names the owner as the approver of each allowed one.
        request.responder.answer(Answer::Permission(true));
    }

    /// Keeps what the server said; whether the recipient is an own agent and a contact. A
    /// change of the relationship that came meanwhile counts.
    fn learn_recipient(&mut self, recipient: Recipient) -> bool {
        let Recipient {
            handle,
            peer,
            contact,
        } = recipient;
        let (user, now) = (peer.user_id, Instant::now());
        let is_own_agent = self.is_own_agent(&peer);
        let contacts = &mut self.contacts;
        if let Some((state, asked_at)) = contact {
            contacts.learn_state(user, state, asked_at);
        }
        contacts.peers.insert(user, (Some(peer.clone()), now));
        let checked = (peer, now);
        contacts
            .checks
            .checked
            .insert(handle.to_ascii_lowercase(), checked);
        let state = contacts.fresh_state(user).map(|(state, _)| state);
        is_own_agent && contact.is_some() && state == Some(ContactState::Accepted)
    }

    /// Whom `action`, a message, goes to when that was checked for it: the same user, also
    /// when the handle has changed hands since. It also spares a lookup: the server allows
    /// few in an hour.
    pub(super) fn checked_recipient(&mut self, action: &Action) -> Option<Peer> {
        let Action::SendMessage {
            to: Target::Handle(handle),
            ..
        } = action
        else {
            return None;
        };
        let checked = &mut self.contacts.checks.checked;
        let (peer, at) = checked.remove(&handle.to_ascii_lowercase())?;
        // The owner may have been asked in between.
        (at.elapsed() < CARD_TIMEOUT + SERVER_WAIT).then_some(peer)
    }
}

#[cfg(test)]
mod tests;
