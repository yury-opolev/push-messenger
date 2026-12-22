//! The storage the one-time backfill needs inside a chat transaction (docs/audit-trail.md,
//! "Backfill"). One row remembers that the backfill ran, where it stopped and what it recorded.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::DomainResult;
use crate::ids::ConversationId;
use crate::model::Entry;

/// How far the backfill got: the last message it read, in the order of (conversation, seq).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillCursor {
    pub conversation: ConversationId,
    pub seq: i64,
}

impl BackfillCursor {
    /// Before every message.
    pub const START: BackfillCursor = BackfillCursor {
        conversation: ConversationId(uuid::Uuid::nil()),
        seq: 0,
    };

    /// After every message of `conversation`.
    pub fn past(conversation: ConversationId) -> BackfillCursor {
        BackfillCursor {
            conversation,
            seq: i64::MAX,
        }
    }
}

/// The backfill's row. The backfill ran when there is one, and ended when `finished_at` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillState {
    pub started_at: DateTime<Utc>,
    /// The audit settings version that started it.
    pub config_version: String,
    pub cursor: BackfillCursor,
    /// The conversations and messages recorded so far.
    pub conversations: u64,
    pub messages: u64,
    pub finished_at: Option<DateTime<Utc>>,
}

/// What one batch adds to the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillProgress {
    pub cursor: BackfillCursor,
    pub conversations: u64,
    pub messages: u64,
}

/// The backfill methods of a [`Tx`](crate::Tx). Each batch is one transaction: its records,
/// the marks of its messages and the new cursor commit together or not at all.
#[async_trait]
pub trait AuditBackfillTx: Send {
    /// The backfill's row; `None` if the backfill never began.
    async fn backfill_state(&mut self) -> DomainResult<Option<BackfillState>>;
    /// The row, locked until the transaction ends, so that a batch runs on one replica at a time.
    async fn lock_backfill(&mut self) -> DomainResult<Option<BackfillState>>;
    /// Writes the row, with the cursor at the start. `false`, and nothing written, when the
    /// row exists. The backfill runs once ever, so a row that was finished stays.
    async fn begin_backfill(&mut self, at: DateTime<Utc>, version: &str) -> DomainResult<bool>;
    /// The conversation of the first live message after `after`, in the order of
    /// (conversation, seq), among the conversations stored as recorded since `recorded_by`
    /// or earlier: their members were told before the backfill began. A live message is a
    /// message that was not deleted.
    async fn next_backfill_conversation(
        &mut self,
        after: BackfillCursor,
        recorded_by: DateTime<Utc>,
    ) -> DomainResult<Option<ConversationId>>;
    /// At most `limit` live messages of `conversation` with a seq above `after_seq`, by seq.
    async fn backfill_messages(
        &mut self,
        conversation: ConversationId,
        after_seq: i64,
        limit: u32,
    ) -> DomainResult<Vec<Entry>>;
    /// Moves the cursor on and adds the batch's counts. The row must exist.
    async fn advance_backfill(&mut self, progress: BackfillProgress) -> DomainResult<()>;
    /// Marks the backfill as finished at `at`. The row must exist.
    async fn finish_backfill(&mut self, at: DateTime<Utc>) -> DomainResult<()>;
}
