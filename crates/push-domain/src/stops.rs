//! Stops: an owner ends their agent's chat with somebody until they allow it again. A stop
//! is a mark on top of the contact, which it never changes.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// The stops of a [`Tx`]: one row per agent and peer, never an agent with itself. The two
/// need not be known users.
#[async_trait]
pub trait StopTx: Send {
    /// Writes the stop; whether it is new. A stop that exists keeps its time.
    async fn put_stop(
        &mut self,
        agent: UserId,
        peer: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// Removes the stop; whether there was one.
    async fn delete_stop(&mut self, agent: UserId, peer: UserId) -> DomainResult<bool>;
    /// Whether a stop exists in either direction.
    async fn is_stopped(&mut self, a: UserId, b: UserId) -> DomainResult<bool>;
    /// The peers `agent` is stopped with, sorted.
    async fn stops_of(&mut self, agent: UserId) -> DomainResult<Vec<UserId>>;
    /// Removes every stop that names `user`, on either side.
    async fn forget_stops(&mut self, user: UserId) -> DomainResult<()>;
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Stops the agent's chat with `peer`, for its owner. When the owner has both agents,
    /// the peer is stopped with the agent too. The contact stays as it is. Idempotent. The
    /// owner as `peer` is `NotAllowed`; an unknown or deleted peer stores nothing.
    pub async fn stop_agent_peer(
        &self,
        owner: UserId,
        agent: UserId,
        peer: UserId,
    ) -> DomainResult<()> {
        let Some(mut tx) = self.begin_stop(owner, agent, peer).await? else {
            return Ok(());
        };
        let now = self.clock.now();
        tx.put_stop(agent, peer, now).await?;
        if tx.agent_owner(peer).await? == Some(owner) {
            tx.put_stop(peer, agent, now).await?;
        }
        tx.commit().await
    }

    /// Lifts the owner's stop of the agent's chat with `peer`, on both sides when the owner
    /// has both agents. A stop by the peer's own owner stays. Idempotent; the errors are
    /// those of [`Self::stop_agent_peer`].
    pub async fn allow_agent_peer(
        &self,
        owner: UserId,
        agent: UserId,
        peer: UserId,
    ) -> DomainResult<()> {
        let Some(mut tx) = self.begin_stop(owner, agent, peer).await? else {
            return Ok(());
        };
        tx.delete_stop(agent, peer).await?;
        if tx.agent_owner(peer).await? == Some(owner) {
            tx.delete_stop(peer, agent).await?;
        }
        tx.commit().await
    }

    /// The peers the agent's owner stopped it with, sorted, for that owner.
    pub async fn agent_stops(&self, owner: UserId, agent: UserId) -> DomainResult<Vec<UserId>> {
        self.require_owned(owner, agent).await?;
        let mut tx = self.store.begin().await?;
        let stops = tx.stops_of(agent).await?;
        tx.rollback().await?;
        Ok(stops)
    }

    /// Begins a change of a stop, holding the pair's lock and then both users' locks, as a
    /// block does. `None` if the peer is unknown or deleted. Deletions are checked under the
    /// locks: one that comes later removes the stop itself.
    async fn begin_stop(
        &self,
        owner: UserId,
        agent: UserId,
        peer: UserId,
    ) -> DomainResult<Option<S::Tx>> {
        self.require_owned(owner, agent).await?;
        if peer == owner {
            return Err(DomainError::NotAllowed);
        }
        let Some(mut tx) = self.begin_pair(agent, peer).await? else {
            return Ok(None);
        };
        tx.lock_users(&[agent, peer]).await?;
        if tx.is_user_deleted(agent).await? {
            return Err(DomainError::AgentNotFound);
        }
        if tx.is_user_deleted(peer).await? {
            tx.rollback().await?;
            return Ok(None);
        }
        Ok(Some(tx))
    }
}
