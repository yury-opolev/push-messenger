//! The refused contact requests and the pauses of the in-memory store.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::InMemoryTx;
use crate::contacts::ContactRefusalTx;
use crate::error::DomainResult;
use crate::ids::UserId;
use crate::model::ContactState;

#[derive(Debug, Clone, Default)]
pub(super) struct ContactRefusals {
    refused: Vec<(UserId, DateTime<Utc>)>,
    pauses: HashMap<UserId, DateTime<Utc>>,
}

#[async_trait]
impl ContactRefusalTx for InMemoryTx {
    async fn log_contact_refusal(
        &mut self,
        sender: UserId,
        at: DateTime<Utc>,
        since: DateTime<Utc>,
    ) -> DomainResult<u32> {
        let refused = &mut self.work.contact_refusals.refused;
        refused.retain(|(user, when)| *user != sender || *when > since);
        refused.push((sender, at));
        let left = refused.iter().filter(|(user, _)| *user == sender).count();
        Ok(u32::try_from(left).unwrap_or(u32::MAX))
    }

    async fn contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        Ok(self.work.contact_refusals.pauses.get(&sender).copied())
    }

    async fn start_contact_pause(
        &mut self,
        sender: UserId,
        until: DateTime<Utc>,
    ) -> DomainResult<()> {
        let state = &mut self.work.contact_refusals;
        state.pauses.insert(sender, until);
        state.refused.retain(|(user, _)| *user != sender);
        Ok(())
    }

    async fn end_contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        Ok(self.work.contact_refusals.pauses.remove(&sender))
    }

    async fn prune_contact_refusals(
        &mut self,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let state = &mut self.work.contact_refusals;
        state.refused.retain(|(_, when)| *when > since);
        state.pauses.retain(|_, until| *until > now);
        Ok(())
    }

    async fn unanswerable_requests(&mut self, limit: u32) -> DomainResult<Vec<(UserId, UserId)>> {
        let contacts = &self.work.contacts;
        let lost = contacts.iter().filter(|((sender, peer), state)| {
            **state == ContactState::RequestedOut
                && contacts.get(&(*peer, *sender)) != Some(&ContactState::RequestedIn)
        });
        Ok(lost.map(|(pair, _)| *pair).take(limit as usize).collect())
    }
}
