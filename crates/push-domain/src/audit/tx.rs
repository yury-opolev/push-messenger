//! The storage the audit trail needs inside a chat transaction.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::canonical_json;
use push_audit::record::AuditRecord;

use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, MessageId, UserId};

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
    /// Remembers that the rule recorded `message` when it was sent. The conversation must exist.
    async fn mark_audit_message(
        &mut self,
        conversation: ConversationId,
        message: MessageId,
    ) -> DomainResult<()>;
    /// Whether the rule recorded `message` when it was sent.
    async fn is_audit_message(&mut self, message: MessageId) -> DomainResult<bool>;
    /// Adds a record to the outbox.
    async fn queue_audit_record(&mut self, record: &AuditRecord) -> DomainResult<()>;
    /// At most `limit` rows with an id above `after`, by id.
    async fn audit_outbox(&mut self, after: i64, limit: u32) -> DomainResult<Vec<OutboxRow>>;
}

/// A record as the outbox stores it: canonical JSON text. It keeps every character of a
/// body, `\u0000` included, which a `jsonb` column would refuse.
pub fn encode_record(record: &AuditRecord) -> DomainResult<String> {
    let value = serde_json::to_value(record).map_err(|error| stored(&error))?;
    canonical_json(&value).map_err(|error| stored(&error))
}

/// A record read back from the outbox.
pub fn decode_record(text: &str) -> DomainResult<AuditRecord> {
    serde_json::from_str(text).map_err(|error| stored(&error))
}

fn stored(error: &dyn std::fmt::Display) -> DomainError {
    DomainError::Store(format!("an audit record cannot be stored: {error}"))
}

#[cfg(test)]
mod tests {
    use push_audit::record::chat::{ContentType, MessageSent};
    use push_audit::record::{Actor, Body, Payload, Timestamp};
    use uuid::Uuid;

    use super::*;

    #[test]
    fn a_record_with_a_nul_character_survives_the_outbox_encoding() {
        let record = AuditRecord {
            id: Uuid::nil(),
            occurred_at: Timestamp(chrono::DateTime::UNIX_EPOCH),
            client_ts: None,
            actor: Actor::person(Uuid::nil()),
            conversation_id: None,
            members_at_time: None,
            correlation: None,
            config_version: "v".into(),
            policy_version: None,
            body: Body::Plain(Payload::MessageSent(MessageSent {
                message_id: Uuid::nil(),
                client_msg_id: None,
                content_type: ContentType::Text,
                body: Some("a\0b".into()),
                answer: None,
                attachments: Vec::new(),
            })),
        };
        let text = encode_record(&record).unwrap();
        assert!(!text.contains('\0'));
        assert_eq!(decode_record(&text).unwrap(), record);
        assert!(decode_record("{").is_err());
    }
}
