//! The messages that the limit between agents counts, in `messaging.message`, and the agents
//! of an owner in a chat.

use std::num::NonZeroU32;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{AgentChatTx, ConversationId, DomainResult, UserId};
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl AgentChatTx for PgTx {
    async fn nth_newest_message_at(
        &mut self,
        conversation: ConversationId,
        nth: NonZeroU32,
    ) -> DomainResult<Option<DateTime<Utc>>> {
        // `kind = 1` lets the index `message_history` serve it: the scan reads the newest
        // rows and stops at the `nth` message.
        sqlx::query_scalar(
            "SELECT server_ts FROM messaging.message \
             WHERE conversation_id = $1 AND kind = 1 ORDER BY seq DESC OFFSET $2 LIMIT 1",
        )
        .bind(conversation.0)
        .bind(i64::from(nth.get()) - 1)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)
    }

    async fn owned_agents_in(
        &mut self,
        conversation: ConversationId,
        owner: UserId,
    ) -> DomainResult<Vec<UserId>> {
        let agents: Vec<Uuid> = sqlx::query_scalar(
            "SELECT member.user_id FROM messaging.conversation_member member \
             JOIN messaging.agent_owner agent ON agent.agent_user_id = member.user_id \
             WHERE member.conversation_id = $1 AND agent.owner_user_id = $2 \
             ORDER BY member.user_id",
        )
        .bind(conversation.0)
        .bind(owner.0)
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        Ok(agents.into_iter().map(UserId).collect())
    }
}
