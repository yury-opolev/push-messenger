//! The messages that the limit between agents counts, in `messaging.message`.

use std::num::NonZeroU32;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{AgentChatTx, ConversationId, DomainResult};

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
}
