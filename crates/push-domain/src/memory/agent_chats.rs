//! The messages that the limit between agents counts, and the agents of an owner in a chat,
//! in the in-memory store.

use std::num::NonZeroU32;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::InMemoryTx;
use crate::agent_chat_limit::AgentChatTx;
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::EntryKind;

#[async_trait]
impl AgentChatTx for InMemoryTx {
    async fn nth_newest_message_at(
        &mut self,
        conversation: ConversationId,
        nth: NonZeroU32,
    ) -> DomainResult<Option<DateTime<Utc>>> {
        let older = usize::try_from(nth.get() - 1).unwrap_or(usize::MAX);
        Ok(self
            .work
            .entries
            .range((conversation, i64::MIN)..=(conversation, i64::MAX))
            .rev()
            .filter(|(_, entry)| entry.kind == EntryKind::Message)
            .nth(older)
            .map(|(_, entry)| entry.server_ts))
    }

    async fn owned_agents_in(
        &mut self,
        conversation: ConversationId,
        owner: UserId,
    ) -> DomainResult<Vec<UserId>> {
        // The map is sorted by conversation, then by user.
        let members = self.work.members.keys();
        Ok(members
            .filter(|(chat, _)| *chat == conversation)
            .map(|(_, user)| *user)
            .filter(|user| self.work.agent_owners.get(user) == Some(&owner))
            .collect())
    }
}
