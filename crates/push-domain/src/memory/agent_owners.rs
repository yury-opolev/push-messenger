//! The owners of agents, and the computers of session agents, in the in-memory store.

use async_trait::async_trait;

use super::InMemoryTx;
use super::constraints::missing;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ComputerId, UserId};
use crate::sessions::AgentOwnerTx;

#[async_trait]
impl AgentOwnerTx for InMemoryTx {
    async fn record_agent_owner(&mut self, agent: UserId, owner: UserId) -> DomainResult<bool> {
        if !self.work.users.contains(&agent) || !self.work.users.contains(&owner) || agent == owner
        {
            return Err(missing("agent or owner"));
        }
        match self.work.agent_owners.get(&agent) {
            Some(existing) if *existing != owner => {
                Err(DomainError::Store("agent owner mismatch".into()))
            }
            Some(_) => Ok(false),
            None => {
                self.work.agent_owners.insert(agent, owner);
                Ok(true)
            }
        }
    }
    async fn record_session_agent(
        &mut self,
        agent: UserId,
        computer: ComputerId,
    ) -> DomainResult<()> {
        if !self.work.agent_owners.contains_key(&agent) {
            return Err(missing("agent"));
        }
        self.work.session_computers.entry(agent).or_insert(computer);
        Ok(())
    }

    async fn session_computer(&mut self, user: UserId) -> DomainResult<Option<ComputerId>> {
        Ok(self.work.session_computers.get(&user).copied())
    }
}
