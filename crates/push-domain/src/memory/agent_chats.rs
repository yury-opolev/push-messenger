//! The messages that the limit between agents counts, in the in-memory store.

use std::num::NonZeroU32;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::InMemoryTx;
use crate::agent_chat_limit::AgentChatTx;
use crate::error::DomainResult;
use crate::ids::ConversationId;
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
}
