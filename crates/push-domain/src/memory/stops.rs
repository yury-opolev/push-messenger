//! The stops of the in-memory store, and what it forgets of a deleted agent.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryTx, State};
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::stops::StopTx;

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
