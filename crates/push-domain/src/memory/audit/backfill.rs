//! The backfill row of the in-memory store.

use std::ops::Bound;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::audit::{AuditBackfillTx, BackfillCursor, BackfillProgress, BackfillState};
use crate::error::{DomainError, DomainResult};
use crate::ids::ConversationId;
use crate::memory::InMemoryTx;
use crate::model::{Entry, EntryKind};

impl InMemoryTx {
    /// The live messages after `after`, in the order of (conversation, seq).
    fn live_after(&self, after: BackfillCursor) -> impl Iterator<Item = &Entry> {
        let start = Bound::Excluded((after.conversation, after.seq));
        self.work
            .entries
            .range((start, Bound::Unbounded))
            .map(|(_, entry)| entry)
            .filter(|entry| entry.kind == EntryKind::Message && entry.deleted_at.is_none())
            .filter(|entry| {
                let audit = &self.work.audit;
                audit.pre_trail(entry.conversation_id, entry.server_ts)
            })
    }
}

#[async_trait]
impl AuditBackfillTx for InMemoryTx {
    async fn backfill_state(&mut self) -> DomainResult<Option<BackfillState>> {
        Ok(self.work.audit.backfill.clone())
    }

    async fn lock_backfill(&mut self) -> DomainResult<Option<BackfillState>> {
        // A transaction of the in-memory store holds the whole store already.
        Ok(self.work.audit.backfill.clone())
    }

    async fn begin_backfill(&mut self, at: DateTime<Utc>, version: &str) -> DomainResult<bool> {
        let row = &mut self.work.audit.backfill;
        if row.is_some() {
            return Ok(false);
        }
        *row = Some(BackfillState {
            started_at: at,
            config_version: version.to_string(),
            cursor: BackfillCursor::START,
            conversations: 0,
            messages: 0,
            finished_at: None,
        });
        Ok(true)
    }

    async fn next_backfill_conversation(
        &mut self,
        after: BackfillCursor,
        recorded_by: DateTime<Utc>,
    ) -> DomainResult<Option<ConversationId>> {
        let states = &self.work.audit;
        let consented = |entry: &&Entry| {
            states
                .recorded_since(entry.conversation_id)
                .is_some_and(|since| since <= recorded_by)
        };
        Ok(self
            .live_after(after)
            .find(consented)
            .map(|entry| entry.conversation_id))
    }

    async fn backfill_messages(
        &mut self,
        conversation: ConversationId,
        after_seq: i64,
        limit: u32,
    ) -> DomainResult<Vec<Entry>> {
        let after = BackfillCursor {
            conversation,
            seq: after_seq,
        };
        Ok(self
            .live_after(after)
            .take_while(|entry| entry.conversation_id == conversation)
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn advance_backfill(&mut self, progress: BackfillProgress) -> DomainResult<()> {
        let row = self.work.audit.backfill.as_mut();
        let row = row.ok_or_else(|| DomainError::Store("the backfill has no row".into()))?;
        row.cursor = progress.cursor;
        row.conversations += progress.conversations;
        row.messages += progress.messages;
        Ok(())
    }

    async fn finish_backfill(&mut self, at: DateTime<Utc>) -> DomainResult<()> {
        let row = self.work.audit.backfill.as_mut();
        let row = row.ok_or_else(|| DomainError::Store("the backfill has no row".into()))?;
        row.finished_at = Some(at);
        Ok(())
    }
}
