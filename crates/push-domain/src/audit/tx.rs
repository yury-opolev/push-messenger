//! The storage the audit trail needs inside a chat transaction.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::canonical_json;
use push_audit::record::{AuditRecord, Day};
use uuid::Uuid;

use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, ComputerId, ConversationId, MessageId, UserId};

/// What decides whether a member keeps a conversation recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditMember {
    pub user: UserId,
    /// The owner, when the member is an owned agent.
    pub owner: Option<UserId>,
    /// The computer, when the member is the agent of a session.
    pub computer: Option<ComputerId>,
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

/// Whether a conversation is recorded, and whether its next record lists the members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingState {
    pub recorded: bool,
    /// Set when the conversation becomes recorded, cleared by the next record queued.
    pub snapshot_due: bool,
}

/// A message that the rule recorded when it was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedMessage {
    /// The seq of the entry whose body the trail holds in full: the message or its latest
    /// recorded edit. `None` when no record holds a body of it.
    pub captured_seq: Option<i64>,
}

/// What the runs of message-svc remember about audit (C14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRun {
    /// The last run to start had audit on.
    pub enabled: bool,
    /// Rises each time a run with audit on starts. A sweep holds to one generation.
    pub generation: i64,
    /// The conversations recorded in that generation were told that audit is off.
    pub swept: bool,
}

/// What a run with audit off reads to decide whether to sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditStart {
    pub run: Option<AuditRun>,
    /// Some conversation is stored recorded.
    pub recorded: bool,
}

/// A member's view flags of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberView {
    pub user: UserId,
    pub hidden: bool,
    /// The other member of a direct conversation was deleted.
    pub peer_deleted: bool,
}

/// The software an agent's bridge reports with its actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentVersions {
    pub bridge: String,
    pub tray: String,
    pub backend_name: String,
    pub backend_version: String,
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
    /// The conversation's recording state; `None` if it was never recorded.
    async fn audit_recording(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Option<RecordingState>>;
    /// Stores the conversation's recording state. Its `since` becomes `at` only when
    /// `recorded` changes. The conversation must exist.
    async fn set_audit_recording(
        &mut self,
        conversation: ConversationId,
        state: RecordingState,
        at: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Remembers that the rule recorded `message` when it was sent, and which body revision
    /// the trail holds in full. A second call replaces the revision. The conversation must
    /// exist.
    async fn mark_audit_message(
        &mut self,
        conversation: ConversationId,
        message: MessageId,
        captured_seq: Option<i64>,
    ) -> DomainResult<()>;
    /// The message, if the rule recorded it when it was sent.
    async fn audit_message(&mut self, message: MessageId) -> DomainResult<Option<RecordedMessage>>;
    /// Adds a record to the outbox. With a `bound`, the record counts against it: when this
    /// transaction's share of the bound is full, the record is refused, and the refusal is
    /// counted for the sink writer's next `sink.outage` record. Both count only if the
    /// transaction commits. Without a bound, the record is the trail's own and does not
    /// count. Returns whether the record was queued.
    async fn queue_audit_record(
        &mut self,
        record: &AuditRecord,
        bound: Option<i64>,
    ) -> DomainResult<bool>;
    /// Whether the sink takes this transaction's records now: the sink writer's heartbeat
    /// holds by the database clock, and the transaction's share of `bound` has room.
    async fn audit_sink_admits(&mut self, bound: i64) -> DomainResult<bool>;
    /// Whether the sink takes `records` more of this transaction's records within the first
    /// half of its share: the heartbeat holds by the database clock, and the share of `bound`
    /// that the transaction counts in has room for them with its waiting records. The backfill
    /// asks, so that live records keep the other half.
    async fn audit_sink_has_room(&mut self, bound: i64, records: i64) -> DomainResult<bool>;
    /// Makes `version` the current audit settings, and remembers it with its redacted
    /// `settings`. `None` when it was current already; otherwise the version before, if any.
    /// The caller then queues an `audit.config` record in the same transaction.
    async fn register_audit_config(
        &mut self,
        version: &str,
        settings: &str,
    ) -> DomainResult<Option<Option<String>>>;
    /// At most `limit` rows with an id above `after`, by id.
    async fn audit_outbox(&mut self, after: i64, limit: u32) -> DomainResult<Vec<OutboxRow>>;
    /// When chat first learned that `user` was deleted: the time of its tombstone.
    async fn user_deleted_at(&mut self, user: UserId) -> DomainResult<Option<DateTime<Utc>>>;
    /// Notes that the change of a computer in this event is recorded. `false` when it was noted
    /// in the last 30 days: the event came twice.
    async fn mark_audit_computer_change(&mut self, event: Uuid) -> DomainResult<bool>;
    /// Remembers that the trail has the deletion of `user`. Returns whether it is new.
    async fn mark_audit_account_deleted(
        &mut self,
        user: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// Takes the conversation's lock, the one that appends take, without taking a `seq`.
    /// `ConversationNotFound` when there is no such conversation.
    async fn lock_audit_conversation(&mut self, conversation: ConversationId) -> DomainResult<()>;
    /// Remembers the policy version that held an outgoing action. The action must exist.
    async fn put_audit_held_action(&mut self, action: Uuid, policy: &str) -> DomainResult<()>;
    /// The policy version that held the action, if the trail remembered one.
    async fn audit_held_action(&mut self, action: Uuid) -> DomainResult<Option<String>>;
    /// The id that stands for the invite with this code in the trail. The code itself is
    /// never recorded.
    async fn audit_invite(&mut self, code: &str) -> DomainResult<Option<Uuid>>;
    /// Gives the invite with this code its id for the trail. The invite must exist.
    async fn put_audit_invite(&mut self, code: &str, invite: Uuid) -> DomainResult<()>;
    /// The view flags of every member row of the conversation, by user.
    async fn audit_member_views(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Vec<MemberView>>;
    /// The stored run row; `None` if no run ever wrote one.
    async fn audit_run(&mut self) -> DomainResult<Option<AuditRun>>;
    /// The run row and whether any conversation is stored recorded, in one read.
    async fn audit_start(&mut self) -> DomainResult<AuditStart>;
    /// The stored row, locked against [`Self::begin_audit_on`] until the transaction ends.
    async fn lock_audit_run(&mut self) -> DomainResult<Option<AuditRun>>;
    /// A run with audit on starts: enabled, the next generation, not swept.
    async fn begin_audit_on(&mut self, at: DateTime<Utc>) -> DomainResult<()>;
    /// A run with audit off claims the sweep of `generation`: disabled, still not swept.
    /// `false` when another generation started meanwhile.
    async fn claim_audit_off(&mut self, generation: i64, at: DateTime<Utc>) -> DomainResult<bool>;
    /// Marks the sweep of `generation` done, if audit is still off in that generation and
    /// no conversation is stored recorded. Returns whether it did.
    async fn finish_audit_off(&mut self, generation: i64, at: DateTime<Utc>) -> DomainResult<bool>;
    /// At most `limit` conversations whose stored state is recorded, by id.
    async fn recorded_conversations(&mut self, limit: u32) -> DomainResult<Vec<ConversationId>>;
    /// Claims a batch of agent actions. `false` when the agent claimed `batch` before, so
    /// the batch is a replay. Forgets claims more than a day older than `at`, a hundred at a
    /// time.
    async fn claim_agent_batch(
        &mut self,
        batch: Uuid,
        agent: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// Remembers the software the agent's bridge reported, replacing its earlier report.
    /// The agent must exist.
    async fn report_agent_client(
        &mut self,
        agent: UserId,
        versions: &AgentVersions,
        at: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Queues the copy of an attachment's encrypted bytes for the sink writer. The row keeps
    /// what the copy needs (the object, its wrapped key and its SHA-256), so it works after
    /// the attachment is deleted, and the byte garbage collector leaves the object alone
    /// until the row is gone. `false`, and nothing queued, when the attachment has no
    /// encrypted object to copy. Queuing the same attachment again keeps the first row.
    async fn queue_attachment_copy(
        &mut self,
        attachment: AttachmentId,
        day: Day,
        at: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// Removes the copy row of an attachment, as the sink writer does when the copy is made
    /// or cannot be. Message-svc never calls it. `false` when there was no such row.
    async fn finish_attachment_copy(&mut self, attachment: AttachmentId) -> DomainResult<bool>;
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
