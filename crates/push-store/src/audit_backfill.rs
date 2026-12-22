//! The backfill row in `messaging.audit_backfill` (migration 0029) and the reads of the live
//! messages it covers.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::audit::{AuditBackfillTx, BackfillCursor, BackfillProgress, BackfillState};
use push_domain::{ConversationId, DomainError, DomainResult, Entry, EntryKind};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::codes::encode;
use crate::error::store_error;
use crate::rows::{self, entry_columns};
use crate::store::PgTx;

const STATE: &str = "SELECT started_at, config_version, cursor_conversation, cursor_seq, \
    conversations, messages, finished_at FROM messaging.audit_backfill";

/// Writes the row once: a row that exists, finished or not, stays.
const BEGIN: &str = "INSERT INTO messaging.audit_backfill \
    (started_at, config_version, cursor_conversation, cursor_seq) VALUES ($1, $2, $3, 0) \
    ON CONFLICT (singleton) DO NOTHING";

/// The live messages are the ones of `message_live`: a message that was not deleted. Only
/// conversations stored as recorded by `$4` count: their members were told by then. Only the
/// messages stored before the conversation's `first_at` count: the live rule decided on the rest.
const NEXT: &str = "SELECT m.conversation_id FROM messaging.message m \
    JOIN messaging.audit_conversation_state s \
    ON s.conversation_id = m.conversation_id AND s.recorded AND s.since <= $4 \
    AND m.server_ts < s.first_at \
    WHERE (m.conversation_id, m.seq) > ($1, $2) AND m.kind = $3 AND m.deleted_at IS NULL \
    ORDER BY m.conversation_id, m.seq LIMIT 1";

fn state(row: &PgRow) -> Result<BackfillState, sqlx::Error> {
    let conversations: i64 = row.try_get("conversations")?;
    let messages: i64 = row.try_get("messages")?;
    Ok(BackfillState {
        started_at: row.try_get("started_at")?,
        config_version: row.try_get("config_version")?,
        cursor: BackfillCursor {
            conversation: ConversationId(row.try_get("cursor_conversation")?),
            seq: row.try_get("cursor_seq")?,
        },
        conversations: u64::try_from(conversations).unwrap_or_default(),
        messages: u64::try_from(messages).unwrap_or_default(),
        finished_at: row.try_get("finished_at")?,
    })
}

impl PgTx {
    async fn read_backfill(&mut self, lock: &str) -> DomainResult<Option<BackfillState>> {
        let row = sqlx::query(&format!("{STATE}{lock}"))
            .fetch_optional(self.conn())
            .await
            .map_err(store_error)?;
        row.as_ref().map(state).transpose().map_err(store_error)
    }
}

fn counted(count: u64) -> DomainResult<i64> {
    i64::try_from(count).map_err(|_| DomainError::Store("a backfill count is too large".into()))
}

#[async_trait]
impl AuditBackfillTx for PgTx {
    async fn backfill_state(&mut self) -> DomainResult<Option<BackfillState>> {
        self.read_backfill("").await
    }

    async fn lock_backfill(&mut self) -> DomainResult<Option<BackfillState>> {
        self.read_backfill(" FOR UPDATE").await
    }

    async fn begin_backfill(&mut self, at: DateTime<Utc>, version: &str) -> DomainResult<bool> {
        let inserted = sqlx::query(BEGIN)
            .bind(at)
            .bind(version)
            .bind(BackfillCursor::START.conversation.0)
            .execute(self.conn())
            .await
            .map_err(store_error)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn next_backfill_conversation(
        &mut self,
        after: BackfillCursor,
        recorded_by: DateTime<Utc>,
    ) -> DomainResult<Option<ConversationId>> {
        let next: Option<Uuid> = sqlx::query_scalar(NEXT)
            .bind(after.conversation.0)
            .bind(after.seq)
            .bind(encode(EntryKind::Message))
            .bind(recorded_by)
            .fetch_optional(self.conn())
            .await
            .map_err(store_error)?;
        Ok(next.map(ConversationId))
    }

    async fn backfill_messages(
        &mut self,
        conversation: ConversationId,
        after_seq: i64,
        limit: u32,
    ) -> DomainResult<Vec<Entry>> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            entry_columns!(),
            " FROM messaging.message e WHERE e.conversation_id = $1 AND e.seq > $2 \
             AND e.kind = $3 AND e.deleted_at IS NULL \
             AND e.server_ts < (SELECT first_at FROM messaging.audit_conversation_state \
                          WHERE conversation_id = e.conversation_id) \
             ORDER BY e.seq LIMIT $4"
        ))
        .bind(conversation.0)
        .bind(after_seq)
        .bind(encode(EntryKind::Message))
        .bind(i64::from(limit))
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| rows::entry(row).map_err(store_error))
            .collect()
    }

    async fn advance_backfill(&mut self, progress: BackfillProgress) -> DomainResult<()> {
        let moved = sqlx::query(
            "UPDATE messaging.audit_backfill SET cursor_conversation = $1, cursor_seq = $2, \
             conversations = conversations + $3, messages = messages + $4",
        )
        .bind(progress.cursor.conversation.0)
        .bind(progress.cursor.seq)
        .bind(counted(progress.conversations)?)
        .bind(counted(progress.messages)?)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        match moved.rows_affected() {
            1 => Ok(()),
            _ => Err(DomainError::Store("the backfill has no row".into())),
        }
    }

    async fn finish_backfill(&mut self, at: DateTime<Utc>) -> DomainResult<()> {
        let done = sqlx::query("UPDATE messaging.audit_backfill SET finished_at = $1")
            .bind(at)
            .execute(self.conn())
            .await
            .map_err(store_error)?;
        match done.rows_affected() {
            1 => Ok(()),
            _ => Err(DomainError::Store("the backfill has no row".into())),
        }
    }
}
