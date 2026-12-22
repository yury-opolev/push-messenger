//! The stops of the in-memory store, and what it forgets of a deleted agent.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryTx, State};
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::stops::StopTx;

/// The in-memory store has no user locks to take.
#[cfg(not(test))]
pub(super) fn users_locked(_state: &mut State, _users: &[UserId]) -> DomainResult<()> {
    Ok(())
}

#[cfg(test)]
pub(super) use lock_probe::users_locked;

/// See [`Tx::forget_agent`](crate::Tx::forget_agent).
pub(super) fn forget_agent(state: &mut State, agent: UserId) {
    state.agent_policies.remove(&agent);
    state.agent_requests.retain(|(row, _, _)| *row != agent);
    state.agent_settings.remove(&agent);
    state.outgoing.retain(|_, action| action.agent != agent);
    state.agent_actions.retain(|(row, ..)| *row != agent);
}

#[async_trait]
impl StopTx for InMemoryTx {
    async fn put_stop(
        &mut self,
        agent: UserId,
        peer: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        if agent == peer {
            return Err(DomainError::Store(
                "check violation: a stop needs two users".into(),
            ));
        }
        let stops = &mut self.work.stops;
        let is_new = !stops.contains_key(&(agent, peer));
        stops.entry((agent, peer)).or_insert(at);
        Ok(is_new)
    }

    async fn delete_stop(&mut self, agent: UserId, peer: UserId) -> DomainResult<bool> {
        Ok(self.work.stops.remove(&(agent, peer)).is_some())
    }

    async fn is_stopped(&mut self, a: UserId, b: UserId) -> DomainResult<bool> {
        let stops = &self.work.stops;
        Ok(stops.contains_key(&(a, b)) || stops.contains_key(&(b, a)))
    }

    async fn stops_of(&mut self, agent: UserId) -> DomainResult<Vec<UserId>> {
        // The map is sorted by agent, then by peer.
        let rows = self.work.stops.keys();
        Ok(rows
            .filter(|(owner, _)| *owner == agent)
            .map(|(_, peer)| *peer)
            .collect())
    }

    async fn forget_stops(&mut self, user: UserId) -> DomainResult<()> {
        self.work
            .stops
            .retain(|(agent, peer), _| *agent != user && *peer != user);
        Ok(())
    }
}

/// What a unit test sees of the user locks, which the store-wide lock otherwise hides. It
/// watches the test's own thread.
#[cfg(test)]
pub(crate) mod lock_probe {
    use std::cell::{Cell, RefCell};

    use chrono::Utc;

    use super::State;
    use crate::error::DomainResult;
    use crate::ids::UserId;

    thread_local! {
        static TAKEN: RefCell<Vec<Vec<UserId>>> = const { RefCell::new(Vec::new()) };
        static STOP: Cell<Option<(UserId, UserId)>> = const { Cell::new(None) };
    }

    /// The users of every lock taken since the last call.
    pub(crate) fn taken() -> Vec<Vec<UserId>> {
        TAKEN.take()
    }

    /// Makes the next lock find a stop of `agent` with `peer`, as if it had been committed
    /// while the caller waited for the lock.
    pub(crate) fn stop_at_next_lock(agent: UserId, peer: UserId) {
        STOP.set(Some((agent, peer)));
    }

    pub(in crate::memory) fn users_locked(state: &mut State, users: &[UserId]) -> DomainResult<()> {
        TAKEN.with_borrow_mut(|taken| taken.push(users.to_vec()));
        if let Some(pair) = STOP.take() {
            state.stops.insert(pair, Utc::now());
        }
        Ok(())
    }
}
