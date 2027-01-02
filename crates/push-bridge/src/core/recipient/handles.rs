//! Who a handle is, as the server said during this connection. So an agent that writes many messages
//! to somebody asks once. The user id is what counts: a message goes to the account that had the
//! handle when it was asked for, and never to one that took it over. The server decides about each
//! message all the same, so a wrong entry lets nothing through. It lives in memory only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use push_sdk::{OtherSession, UserId};
use tokio::time::Instant;

use crate::actions::ActionCode;
use crate::messenger::Peer;

/// The most entries. The one that was not used for the longest time goes first.
const MOST: usize = 256;
/// How long an entry of an own session is good without being asked for again.
const LONGEST: Duration = Duration::from_secs(4 * 60 * 60);
/// The same for anybody else, whose handle can become free and go to somebody new. The list of
/// sessions is not read more often for a handle that it does not have.
const SHORT: Duration = Duration::from_secs(60);

/// The entries, shared with the work in the background.
#[derive(Clone, Default)]
pub(in crate::core) struct Handles(Arc<Mutex<Memory>>);

#[derive(Default)]
struct Memory {
    /// By handle in small letters, without the `@`.
    entries: HashMap<String, Entry>,
    /// Counts the uses.
    uses: u64,
    /// When this connection began, or something was last found to be no longer true. An answer to a
    /// question from before may be wrong.
    since: Option<Instant>,
    /// The owner, for the agent of a session: only that one can read the list of sessions.
    owner: Option<UserId>,
    listed_at: Option<Instant>,
}

struct Entry {
    peer: Peer,
    asked_at: Instant,
    used: u64,
    /// It is a session of the same owner.
    is_session: bool,
}

impl Entry {
    fn is_good(&self) -> bool {
        let longest = if self.is_session { LONGEST } else { SHORT };
        self.asked_at.elapsed() < longest
    }
}

fn key(handle: &str) -> String {
    handle.to_lowercase()
}

impl Handles {
    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user with `handle`, and when the server said so.
    pub(in crate::core) fn get(&self, handle: &str) -> Option<(Peer, Instant)> {
        let mut memory = self.memory();
        let key = key(handle);
        if !memory.entries.get(&key)?.is_good() {
            memory.entries.remove(&key);
            return None;
        }
        memory.uses += 1;
        let used = memory.uses;
        let entry = memory.entries.get_mut(&key)?;
        entry.used = used;
        Some((entry.peer.clone(), entry.asked_at))
    }

    /// Whether the agent with `handle` can be a session of the same owner. Only the list says that
    /// it is none.
    pub(in crate::core) fn may_be_session(&self, handle: &str) -> bool {
        let memory = self.memory();
        let entry = memory.entries.get(&key(handle));
        memory.listed_at.is_none() || entry.is_none_or(|entry| entry.is_session)
    }

    /// This agent is of a session of `owner`.
    pub(in crate::core) fn of_session(&self, owner: UserId) {
        self.memory().owner = Some(owner);
    }

    /// Whose sessions the list has, when reading it may help to find a handle.
    pub(in crate::core) fn owner_to_list(&self) -> Option<UserId> {
        let memory = self.memory();
        let is_new = memory.listed_at.is_some_and(|at| at.elapsed() < SHORT);
        memory.owner.filter(|_| !is_new)
    }

    /// The server showed `peer` when it was asked at `asked_at`.
    pub(in crate::core) fn learn(&self, peer: &Peer, asked_at: Instant) {
        self.memory().learn(peer, asked_at);
    }

    /// The server refused something for the user with `handle`. When that is about the user, the
    /// next message asks again.
    pub(in crate::core) fn refused(&self, handle: &str, code: ActionCode) {
        let is_about_them = matches!(
            code,
            ActionCode::NotFound
                | ActionCode::NotContact
                | ActionCode::NotAllowed
                | ActionCode::ContactUnavailable
        );
        if is_about_them {
            let mut memory = self.memory();
            memory.entries.remove(&key(handle));
            memory.since = Some(Instant::now());
        }
    }

    /// `user` is no contact any more, or cannot be seen.
    pub(in crate::core) fn forget(&self, user: UserId) {
        let mut memory = self.memory();
        memory.forget(user);
        memory.since = Some(Instant::now());
    }

    /// The server listed the `sessions` of `owner`, all that are not archived. One that is only
    /// offline is among them.
    pub(in crate::core) fn listed(
        &self,
        owner: UserId,
        sessions: &[OtherSession],
        asked_at: Instant,
    ) {
        self.memory().listed(owner, sessions, asked_at);
    }

    /// A new connection, or a new sign-in: everything is asked again.
    pub(in crate::core) fn begin(&self) {
        let mut memory = self.memory();
        *memory = Memory {
            since: Some(Instant::now()),
            owner: memory.owner,
            ..Memory::default()
        };
    }
}

impl Memory {
    fn learn(&mut self, peer: &Peer, asked_at: Instant) {
        let is_old = self.since.is_some_and(|since| asked_at < since);
        if is_old || peer.handle.is_empty() {
            return;
        }
        let key = key(&peer.handle);
        let known = self.entries.get(&key);
        if known.is_some_and(|known| known.asked_at > asked_at) {
            return;
        }
        let is_it = |known: &&Entry| known.peer.user_id == peer.user_id;
        // A lookup never says who is a session.
        let was_session = known.filter(is_it).is_some_and(|known| known.is_session);
        // The user may have had another handle.
        self.forget(peer.user_id);
        if !self.entries.contains_key(&key) && self.entries.len() >= MOST {
            self.drop_least_used();
        }
        self.uses += 1;
        let entry = Entry {
            peer: peer.clone(),
            asked_at,
            used: self.uses,
            is_session: peer.is_session || was_session,
        };
        self.entries.insert(key, entry);
    }

    fn forget(&mut self, user: UserId) {
        self.entries.retain(|_, entry| entry.peer.user_id != user);
    }

    fn drop_least_used(&mut self) {
        let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.used);
        if let Some(key) = oldest.map(|(key, _)| key.clone()) {
            self.entries.remove(&key);
        }
    }

    fn listed(&mut self, owner: UserId, sessions: &[OtherSession], asked_at: Instant) {
        self.listed_at = Some(asked_at);
        self.since = self.since.max(Some(asked_at));
        self.entries.retain(|handle, entry| {
            let user = entry.peer.user_id;
            match sessions.iter().find(|session| session.user_id == user) {
                // An older server does not say the handle.
                Some(session) => session
                    .handle
                    .as_deref()
                    .is_none_or(|now| key(now) == *handle),
                None => !entry.is_session,
            }
        });
        for session in sessions {
            let Some(handle) = &session.handle else {
                continue;
            };
            // The list takes no place from what is in use.
            if self.entries.len() >= MOST && !self.entries.contains_key(&key(handle)) {
                continue;
            }
            self.learn(&peer_of(owner, session, handle), asked_at);
            if let Some(entry) = self.entries.get_mut(&key(handle)) {
                entry.is_session = entry.peer.user_id == session.user_id;
            }
        }
    }
}

/// A session in the list, as a lookup of its handle shows it: that never says since when its
/// computer is connected.
fn peer_of(owner: UserId, session: &OtherSession, handle: &str) -> Peer {
    Peer {
        user_id: session.user_id,
        handle: handle.to_owned(),
        agent: true,
        owner: Some(owner),
        name: session.display_name.clone(),
        is_session: false,
        connected_since_ms: None,
    }
}

#[cfg(test)]
mod tests;
