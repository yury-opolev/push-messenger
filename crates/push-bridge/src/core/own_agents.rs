//! The agent writes to the owner's other agents without a card. The backend says whom a
//! permission request writes to ([`crate::backend::Backend::message_recipient`]); the
//! server says who that is. Only an accepted contact that is an agent of the same owner is
//! written to without asking. In every other case, and when the server does not say so
//! soon, the owner is asked.
//!
//! The server is asked in the background, so the owner is never held up. The request waits
//! here meanwhile, and goes with its turn, session or process as a card does.
//!
//! The owner is also asked while somebody else may be behind the message
//! ([`super::outsiders`]).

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

pub(super) mod session_texts;
pub(super) mod turn;
pub(super) mod undecided;

/// How long the server may take before the owner is asked.
const SERVER_WAIT: Duration = Duration::from_secs(5);
/// How long an allowed message may take to come: a card beside it may hold it up.
const MESSAGE_WAIT: Duration = CARD_TIMEOUT;

/// The requests whose recipient is being checked, and the recipients of those allowed.
#[derive(Default)]
pub(super) struct Checks {
    next_id: u64,
    waiting: HashMap<u64, BackendRequest>,
    /// One for each allowed message that has not come yet, oldest first.
    allowed: Vec<Allowed>,
}

/// Whom an allowed message goes to.
struct Allowed {
    /// As the backend wrote it.
    handle: String,
    peer: Peer,
    at: Instant,
}

impl Checks {
    fn add(&mut self, request: BackendRequest) -> u64 {
        self.next_id += 1;
        self.waiting.insert(self.next_id, request);
        self.next_id
    }

    /// The turn, the session or the process is gone: whoever still waits for an answer gets
    /// a refusal, and no allowed message is expected any more.
    pub(super) fn clear(&mut self) {
        self.waiting.clear();
        self.allowed.clear();
    }

    /// Whom the next allowed message to `handle` goes to.
    fn take_allowed(&mut self, handle: &str) -> Option<Peer> {
        self.allowed
            .retain(|allowed| allowed.at.elapsed() < MESSAGE_WAIT);
        let is_it = |allowed: &Allowed| allowed.handle.eq_ignore_ascii_case(handle);
        let index = self.allowed.iter().position(is_it)?;
        Some(self.allowed.remove(index).peer)
    }
}

/// Whom a message is for, as the server says.
pub(super) struct Recipient {
    handle: String,
    peer: Peer,
    /// When the server was asked for `peer`.
    peer_at: Instant,
    /// The relationship, and when the server was asked; `None`: it did not say.
    contact: Option<(ContactState, Instant)>,
}

type States = HashMap<UserId, (ContactState, Instant)>;

/// Looks `handle` up, unless `peer` is known, and then the relationship, unless one of
/// `states` is fresh.
async fn look_up<M: Messenger + ?Sized>(
    messenger: &M,
    handle: String,
    peer: Option<(Peer, Instant)>,
    states: States,
) -> Option<Recipient> {
    let asked_at = Instant::now();
    let (peer, peer_at) = match peer {
        Some(known) => known,
        None => (find(messenger, &handle).await.ok()?, asked_at),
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
        peer_at,
        contact,
    })
}

impl<M: Messenger> Core<M> {
    /// The backend asks for a permission or an answer.
    pub(super) async fn open_request(&mut self, request: BackendRequest) {
        match self.backend.message_recipient(&request.kind) {
            Some(handle) if !self.may_hear_outsiders() => self.check_recipient(handle, request),
            _ => self.ask_owner(request).await,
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
        let allowed = recipient.and_then(|recipient| self.allowed_recipient(recipient));
        let Some(allowed) = allowed else {
            return self.ask_owner(request).await;
        };
        self.contacts.checks.allowed.push(allowed);
        tracing::info!(event = "own_agent_message_allowed");
        // The trail gets the message, not a permission: nobody was asked, and the server
        // names the owner as the approver of each allowed one.
        request.responder.answer(Answer::Permission(true));
    }

    /// Keeps what the server said. The recipient, if it is an own agent and a contact, and
    /// no outsider may be behind the message. A change that came meanwhile counts.
    fn allowed_recipient(&mut self, recipient: Recipient) -> Option<Allowed> {
        let peer = recipient.peer;
        let (state, asked_at) = recipient.contact?;
        let contacts = &mut self.contacts;
        contacts.learn_peer(&peer, recipient.peer_at);
        contacts.learn_state(peer.user_id, state, asked_at);
        let state = contacts.fresh_state(peer.user_id).map(|(state, _)| state);
        let is_allowed = self.is_own_agent(&peer)
            && state == Some(ContactState::Accepted)
            && !self.may_hear_outsiders();
        is_allowed.then(|| Allowed {
            handle: recipient.handle,
            peer,
            at: Instant::now(),
        })
    }

    /// Whom `action`, a message, goes to when that is known: the user it was allowed for,
    /// also when the handle has changed hands since. Else the user whose profile was read
    /// lately: the server allows few lookups in an hour, and a check has just made one.
    pub(super) fn checked_recipient(&mut self, action: &Action) -> Option<Peer> {
        let Action::SendMessage {
            to: Target::Handle(handle),
            ..
        } = action
        else {
            return None;
        };
        let allowed = self.contacts.checks.take_allowed(handle);
        allowed.or_else(|| Some(self.contacts.fresh_peer_named(handle)?.0))
    }
}

#[cfg(test)]
pub(super) mod tests;
#[cfg(test)]
mod undecided_tests;
