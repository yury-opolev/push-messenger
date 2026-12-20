//! The audit tables of the in-memory store.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::AuditRecord;
use uuid::Uuid;

use super::{InMemoryTx, missing, views};
use crate::audit::{
    AuditMember, AuditTx, MemberView, OptOutChange, OutboxRow, RecordedMessage, RecordingState,
    decode_record, encode_record,
};
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, MessageId, UserId};

/// `audit_outbox`, `audit_conversation_state`, `audit_message` and `audit_opt_out`.
#[derive(Debug, Clone, Default)]
pub(super) struct AuditState {
    /// Rows as `(id, canonical JSON)`, encoded as Postgres stores them.
    outbox: Vec<(i64, String)>,
    /// The last id given, as the outbox's sequence. A rolled-back id is reused here.
    last_id: i64,
    /// Each state with its `since`.
    conversations: HashMap<ConversationId, (RecordingState, DateTime<Utc>)>,
    opt_outs: HashMap<UserId, OptOutChange>,
    /// Each recorded message with its conversation and captured revision.
    messages: HashMap<MessageId, (ConversationId, Option<i64>)>,
    deleted_accounts: HashMap<UserId, DateTime<Utc>>,
    /// The policy version that held each outgoing action.
    held_actions: HashMap<Uuid, String>,
    /// The trail's id of each invite, by code.
    invites: HashMap<String, Uuid>,
    /// Whether the last run had audit on, and when it said so.
    run: Option<(bool, DateTime<Utc>)>,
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
    ) -> DomainResult<Option<RecordingState>> {
        let state = self.work.audit.conversations.get(&conversation);
        Ok(state.map(|(state, _)| *state))
    }

    async fn set_audit_recording(
        &mut self,
        conversation: ConversationId,
        state: RecordingState,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        let states = &mut self.work.audit.conversations;
        let since = match states.get(&conversation) {
            Some((previous, since)) if previous.recorded == state.recorded => *since,
            _ => at,
        };
        states.insert(conversation, (state, since));
        Ok(())
    }

    async fn mark_audit_message(
        &mut self,
        conversation: ConversationId,
        message: MessageId,
        captured_seq: Option<i64>,
    ) -> DomainResult<()> {
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        let messages = &mut self.work.audit.messages;
        let conversation = messages.get(&message).map_or(conversation, |row| row.0);
        messages.insert(message, (conversation, captured_seq));
        Ok(())
    }

    async fn audit_message(&mut self, message: MessageId) -> DomainResult<Option<RecordedMessage>> {
        let row = self.work.audit.messages.get(&message);
        Ok(row.map(|(_, captured_seq)| RecordedMessage {
            captured_seq: *captured_seq,
        }))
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

    async fn user_deleted_at(&mut self, user: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        Ok(self.work.deleted_users.get(&user).copied())
    }

    async fn mark_audit_account_deleted(
        &mut self,
        user: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let marks = &mut self.work.audit.deleted_accounts;
        Ok(marks.insert(user, at).is_none())
    }

    async fn lock_audit_conversation(&mut self, conversation: ConversationId) -> DomainResult<()> {
        // A transaction of the in-memory store holds the whole store already.
        match self.work.conversations.contains_key(&conversation) {
            true => Ok(()),
            false => Err(DomainError::ConversationNotFound),
        }
    }

    async fn put_audit_held_action(&mut self, action: Uuid, policy: &str) -> DomainResult<()> {
        if !self.work.outgoing.contains_key(&action) {
            return Err(missing("outgoing action"));
        }
        let held = &mut self.work.audit.held_actions;
        held.insert(action, policy.to_string());
        Ok(())
    }

    async fn audit_held_action(&mut self, action: Uuid) -> DomainResult<Option<String>> {
        Ok(self.work.audit.held_actions.get(&action).cloned())
    }

    async fn audit_invite(&mut self, code: &str) -> DomainResult<Option<Uuid>> {
        Ok(self.work.audit.invites.get(code).copied())
    }

    async fn put_audit_invite(&mut self, code: &str, invite: Uuid) -> DomainResult<()> {
        if !self.work.invites.contains_key(code) {
            return Err(missing("invite"));
        }
        let invites = &mut self.work.audit.invites;
        invites.entry(code.to_string()).or_insert(invite);
        Ok(())
    }

    async fn audit_member_views(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Vec<MemberView>> {
        let users = self.work.members.keys();
        let users = users
            .filter(|(id, _)| *id == conversation)
            .map(|(_, user)| *user);
        Ok(users
            .collect::<Vec<_>>()
            .into_iter()
            .map(|user| {
                let flags = views::flags(&self.work, user);
                let own = flags
                    .iter()
                    .find(|flags| flags.conversation_id == conversation);
                MemberView {
                    user,
                    hidden: own.is_some_and(|flags| flags.hidden),
                    peer_deleted: own.is_some_and(|flags| flags.peer_deleted),
                }
            })
            .collect())
    }

    async fn audit_run(&mut self) -> DomainResult<Option<bool>> {
        Ok(self.work.audit.run.map(|(enabled, _)| enabled))
    }

    async fn set_audit_run(&mut self, enabled: bool, at: DateTime<Utc>) -> DomainResult<()> {
        self.work.audit.run = Some((enabled, at));
        Ok(())
    }

    async fn recorded_conversations(&mut self, limit: u32) -> DomainResult<Vec<ConversationId>> {
        let states = &self.work.audit.conversations;
        let mut recorded: Vec<ConversationId> = states
            .iter()
            .filter(|(_, (state, _))| state.recorded)
            .map(|(conversation, _)| *conversation)
            .collect();
        recorded.sort();
        recorded.truncate(limit as usize);
        Ok(recorded)
    }
}
