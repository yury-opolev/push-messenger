//! The storage the audit trail needs inside a chat transaction.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::AuditRecord;

use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};

/// What decides whether a member keeps a conversation recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditMember {
    pub user: UserId,
    /// The owner, when the member is an owned agent.
    pub owner: Option<UserId>,
    /// The member's stored opt-out. The settings decide whether it counts.
    pub opted_out: bool,
}

/// A stored opt-out choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptOutChange {
    pub user: UserId,
    pub opted_out: bool,
    /// The member, or the owner of an agent.
    pub changed_by: UserId,
    pub at: DateTime<Utc>,
}

/// A queued record and its place in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    /// Rises with every row queued; rows may commit in another order.
    pub id: i64,
    pub record: AuditRecord,
}

/// The audit methods of a [`Tx`](crate::Tx). Each runs in the chat transaction, so a
/// record is queued only if the chat change commits.
#[async_trait]
pub trait AuditTx: Send {
    /// The agent owner and stored opt-out of each user, in the order given.
    async fn audit_members(&mut self, users: &[UserId]) -> DomainResult<Vec<AuditMember>>;
    /// Stores an opt-out choice, replacing the user's earlier one. The user must exist.
    async fn set_audit_opt_out(&mut self, change: OptOutChange) -> DomainResult<()>;
    /// Whether the conversation's latest record was recorded; `None` if it never was.
    async fn audit_recording(&mut self, conversation: ConversationId)
    -> DomainResult<Option<bool>>;
    /// Stores whether the conversation is recorded, since `at`. The conversation must exist.
    async fn set_audit_recording(
        &mut self,
        conversation: ConversationId,
        recorded: bool,
        at: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Adds a record to the outbox.
    async fn queue_audit_record(&mut self, record: &AuditRecord) -> DomainResult<()>;
    /// At most `limit` rows with an id above `after`, by id.
    async fn audit_outbox(&mut self, after: i64, limit: u32) -> DomainResult<Vec<OutboxRow>>;
}
