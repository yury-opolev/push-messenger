//! Emoji reactions in PostgreSQL (migrations 0037 and 0038). Every read joins the message and skips
//! deleted ones: an older version of the service deletes a message and leaves its reactions.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{
    ConversationId, DomainError, DomainResult, MAX_UNSEEN_REACTIONS, MessageId, Reaction,
    ReactionChangeId, ReactionCursor, ReactionTx, Unseen, UserId,
};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;

const LIVE: &str = "SELECT r.conversation_id, m.message_id, r.seq, m.sender_id, r.user_id, \
     r.emoji, r.rev \
     FROM messaging.message_reaction r JOIN messaging.message m USING (conversation_id, seq) \
     WHERE m.deleted_at IS NULL";

fn read_reaction(row: &PgRow) -> Result<Reaction, sqlx::Error> {
    Ok(Reaction {
        conversation: ConversationId(row.try_get("conversation_id")?),
        message: MessageId(row.try_get("message_id")?),
        target_seq: row.try_get("seq")?,
        target_sender: UserId(row.try_get("sender_id")?),
        user: UserId(row.try_get("user_id")?),
        emoji: row.try_get("emoji")?,
        rev: row.try_get("rev")?,
    })
}

fn read_unseen(row: &PgRow) -> Result<Unseen, sqlx::Error> {
    let count: i64 = row.try_get("unseen")?;
    Ok(Unseen {
        latest: read_reaction(row)?,
        count: u32::try_from(count).unwrap_or(MAX_UNSEEN_REACTIONS),
    })
}

fn read_all(rows: &[PgRow]) -> DomainResult<Vec<Reaction>> {
    rows.iter()
        .map(read_reaction)
        .collect::<Result<_, _>>()
        .map_err(store_error)
}

#[async_trait]
impl ReactionTx for PgTx {
    async fn lock_conversation(&mut self, conversation: ConversationId) -> DomainResult<()> {
        // The lock of `next_seq`'s UPDATE. FOR UPDATE would also stop the foreign keys that
        // name the conversation, and deadlock with a new device of the same user.
        let found: Option<bool> = sqlx::query_scalar(
            "SELECT true FROM messaging.conversation \
             WHERE conversation_id = $1 FOR NO KEY UPDATE",
        )
        .bind(conversation.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        found.map(drop).ok_or(DomainError::ConversationNotFound)
    }

    async fn log_reaction_change(
        &mut self,
        conversation: ConversationId,
        (user, change, message): (UserId, ReactionChangeId, MessageId),
        at: DateTime<Utc>,
        forget: DateTime<Utc>,
    ) -> DomainResult<bool> {
        sqlx::query(
            "DELETE FROM messaging.reaction_change \
             WHERE conversation_id = $1 AND changed_at < $2",
        )
        .bind(conversation.0)
        .bind(forget)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        let inserted = sqlx::query(
            "INSERT INTO messaging.reaction_change \
                 (conversation_id, user_id, change_id, message_id, changed_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(conversation.0)
        .bind(user.0)
        .bind(change.0)
        .bind(message.0)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        if inserted.rows_affected() == 1 {
            return Ok(true);
        }
        let is_retry: bool = sqlx::query_scalar(
            "SELECT message_id = $4 FROM messaging.reaction_change \
             WHERE conversation_id = $1 AND user_id = $2 AND change_id = $3",
        )
        .bind(conversation.0)
        .bind(user.0)
        .bind(change.0)
        .bind(message.0)
        .fetch_one(self.conn())
        .await
        .map_err(store_error)?;
        match is_retry {
            true => Ok(false),
            false => Err(DomainError::ClientIdConflict),
        }
    }

    async fn reaction_change_times(
        &mut self,
        conversation: ConversationId,
        limit: u32,
    ) -> DomainResult<Vec<DateTime<Utc>>> {
        sqlx::query_scalar(
            "SELECT changed_at FROM messaging.reaction_change \
             WHERE conversation_id = $1 ORDER BY changed_at DESC LIMIT $2",
        )
        .bind(conversation.0)
        .bind(i64::from(limit))
        .fetch_all(self.conn())
        .await
        .map_err(store_error)
    }

    async fn next_reaction_rev(&mut self, conversation: ConversationId) -> DomainResult<i64> {
        sqlx::query_scalar(
            "INSERT INTO messaging.reaction_rev AS r (conversation_id, last_rev) \
             VALUES ($1, 1) \
             ON CONFLICT (conversation_id) DO UPDATE SET last_rev = r.last_rev + 1 \
             RETURNING last_rev",
        )
        .bind(conversation.0)
        .fetch_one(self.conn())
        .await
        .map_err(store_error)
    }

    async fn last_reaction_revs(
        &mut self,
        conversations: &[ConversationId],
    ) -> DomainResult<HashMap<ConversationId, i64>> {
        let ids: Vec<Uuid> = conversations.iter().map(|id| id.0).collect();
        let rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT conversation_id, last_rev FROM messaging.reaction_rev \
             WHERE conversation_id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, rev)| (ConversationId(id), rev))
            .collect())
    }

    async fn put_reaction(&mut self, reaction: &Reaction) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.message_reaction \
                 (conversation_id, seq, user_id, emoji, rev, author_id) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (conversation_id, seq, user_id) DO UPDATE \
             SET emoji = excluded.emoji, rev = excluded.rev, author_id = excluded.author_id",
        )
        .bind(reaction.conversation.0)
        .bind(reaction.target_seq)
        .bind(reaction.user.0)
        .bind(&reaction.emoji)
        .bind(reaction.rev)
        .bind(reaction.target_sender.0)
        .execute(self.conn())
        .await
        .map(drop)
        .map_err(store_error)
    }

    async fn reaction_of(
        &mut self,
        conversation: ConversationId,
        seq: i64,
        user: UserId,
    ) -> DomainResult<Option<Reaction>> {
        let sql = format!("{LIVE} AND r.conversation_id = $1 AND r.seq = $2 AND r.user_id = $3");
        let row = sqlx::query(&sql)
            .bind(conversation.0)
            .bind(seq)
            .bind(user.0)
            .fetch_optional(self.conn())
            .await
            .map_err(store_error)?;
        row.as_ref()
            .map(read_reaction)
            .transpose()
            .map_err(store_error)
    }

    async fn reactions_to(&mut self, messages: &[MessageId]) -> DomainResult<Vec<Reaction>> {
        let ids: Vec<Uuid> = messages.iter().map(|id| id.0).collect();
        let sql = format!(
            "{LIVE} AND r.emoji IS NOT NULL AND m.message_id = ANY($1) \
             ORDER BY r.conversation_id, r.rev"
        );
        let rows = sqlx::query(&sql)
            .bind(ids)
            .fetch_all(self.conn())
            .await
            .map_err(store_error)?;
        read_all(&rows)
    }

    async fn reactions_after(
        &mut self,
        cursor: ReactionCursor,
        visible_from: i64,
        limit: u32,
    ) -> DomainResult<Vec<Reaction>> {
        let sql = format!(
            "{LIVE} AND r.conversation_id = $1 AND r.rev > $2 AND r.seq >= $3 \
             ORDER BY r.rev LIMIT $4"
        );
        let rows = sqlx::query(&sql)
            .bind(cursor.conversation.0)
            .bind(cursor.rev)
            .bind(visible_from)
            .bind(i64::from(limit))
            .fetch_all(self.conn())
            .await
            .map_err(store_error)?;
        read_all(&rows)
    }

    async fn unseen_reactions(
        &mut self,
        user: UserId,
        conversations: &[ConversationId],
    ) -> DomainResult<Vec<Unseen>> {
        let ids: Vec<Uuid> = conversations.iter().map(|id| id.0).collect();
        // The conditions of the index message_reaction_by_author, word for word. The number is
        // counted over the same rows that the latest one is taken from.
        let sql = format!(
            "SELECT latest.* FROM messaging.conversation_member me \
             LEFT JOIN messaging.reaction_seen s USING (conversation_id, user_id) \
             CROSS JOIN LATERAL (SELECT page.*, count(*) OVER () AS unseen \
                 FROM ({LIVE} AND r.conversation_id = me.conversation_id \
                 AND r.rev > coalesce(s.seen_rev, 0) AND r.seq >= me.visible_from_seq \
                 AND r.author_id = me.user_id AND r.user_id <> r.author_id \
                 AND r.emoji IS NOT NULL ORDER BY r.rev DESC LIMIT $3) page \
                 ORDER BY page.rev DESC LIMIT 1) latest \
             WHERE me.user_id = $1 AND me.left_at_seq IS NULL AND me.conversation_id = ANY($2)"
        );
        let rows = sqlx::query(&sql)
            .bind(user.0)
            .bind(ids)
            .bind(i64::from(MAX_UNSEEN_REACTIONS))
            .fetch_all(self.conn())
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(read_unseen)
            .collect::<Result<_, _>>()
            .map_err(store_error)
    }

    async fn mark_reactions_seen(
        &mut self,
        user: UserId,
        conversation: ConversationId,
        rev: i64,
    ) -> DomainResult<bool> {
        let moved = sqlx::query(
            "INSERT INTO messaging.reaction_seen AS s (conversation_id, user_id, seen_rev) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (conversation_id, user_id) \
             DO UPDATE SET seen_rev = excluded.seen_rev WHERE s.seen_rev < excluded.seen_rev",
        )
        .bind(conversation.0)
        .bind(user.0)
        .bind(rev)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(moved.rows_affected() == 1)
    }

    async fn delete_reactions(
        &mut self,
        conversation: ConversationId,
        seq: i64,
    ) -> DomainResult<()> {
        sqlx::query(
            "DELETE FROM messaging.message_reaction WHERE conversation_id = $1 AND seq = $2",
        )
        .bind(conversation.0)
        .bind(seq)
        .execute(self.conn())
        .await
        .map(drop)
        .map_err(store_error)
    }
}
