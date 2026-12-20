//! The audit tables of the in-memory store.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::AuditRecord;

use super::{InMemoryTx, missing};
use crate::audit::{AuditMember, AuditTx, OptOutChange, OutboxRow, decode_record, encode_record};
use crate::error::DomainResult;
use crate::ids::{ConversationId, MessageId, UserId};

/// `audit_outbox`, `audit_conversation_state`, `audit_message` and `audit_opt_out`.
#[derive(Debug, Clone, Default)]
pub(super) struct AuditState {
    /// Rows as `(id, canonical JSON)`, encoded as Postgres stores them.
    outbox: Vec<(i64, String)>,
    /// The last id given, as the outbox's sequence. A rolled-back id is reused here.
    last_id: i64,
    conversations: HashMap<ConversationId, (bool, DateTime<Utc>)>,
    opt_outs: HashMap<UserId, OptOutChange>,
    messages: HashMap<MessageId, ConversationId>,
}

#[async_trait]
impl AuditTx for InMemoryTx {
    async fn audit_members(&mut self, users: &[UserId]) -> DomainResult<Vec<AuditMember>> {
        Ok(users
            .iter()
            .map(|user| AuditMember {
                user: *user,
                owner: self.work.agent_owners.get(user).copied(),
                opted_out: self
                    .work
                    .audit
                    .opt_outs
                    .get(user)
                    .is_some_and(|change| change.opted_out),
            })
            .collect())
    }

    async fn set_audit_opt_out(&mut self, change: OptOutChange) -> DomainResult<()> {
        if !self.work.users.contains(&change.user) {
            return Err(missing("user"));
        }
        self.work.audit.opt_outs.insert(change.user, change);
        Ok(())
    }

    async fn audit_recording(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Option<bool>> {
        let state = self.work.audit.conversations.get(&conversation);
        Ok(state.map(|(recorded, _)| *recorded))
    }

    async fn set_audit_recording(
        &mut self,
        conversation: ConversationId,
        recorded: bool,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        let states = &mut self.work.audit.conversations;
        states.insert(conversation, (recorded, at));
        Ok(())
    }

    async fn mark_audit_message(
        &mut self,
        conversation: ConversationId,
        message: MessageId,
    ) -> DomainResult<()> {
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        self.work.audit.messages.insert(message, conversation);
        Ok(())
    }

    async fn is_audit_message(&mut self, message: MessageId) -> DomainResult<bool> {
        Ok(self.work.audit.messages.contains_key(&message))
    }

    async fn queue_audit_record(&mut self, record: &AuditRecord) -> DomainResult<()> {
        let text = encode_record(record)?;
        let audit = &mut self.work.audit;
        audit.last_id += 1;
        audit.outbox.push((audit.last_id, text));
        Ok(())
    }

    async fn audit_outbox(&mut self, after: i64, limit: u32) -> DomainResult<Vec<OutboxRow>> {
        self.work
            .audit
            .outbox
            .iter()
            .filter(|(id, _)| *id > after)
            .take(limit as usize)
            .map(|(id, text)| {
                Ok(OutboxRow {
                    id: *id,
                    record: decode_record(text)?,
                })
            })
            .collect()
    }
}
