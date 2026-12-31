//! The audit tables of the in-memory store.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::{AuditRecord, Day};
use uuid::Uuid;

use super::{InMemoryTx, missing, views};
use crate::attachments::BlobRecord;

mod backfill;
use crate::audit::{
    AgentVersions, AuditMember, AuditRun, AuditStart, AuditTx, BackfillState, MemberView,
    OptOutChange, OutboxRow, RecordedMessage, RecordingState, decode_record, encode_record,
};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, ConversationId, MessageId, UserId};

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
    /// The events about computers that are recorded.
    computer_changes: HashSet<Uuid>,
    /// The policy version that held each outgoing action.
    held_actions: HashMap<Uuid, String>,
    /// The trail's id of each invite, by code.
    invites: HashMap<String, Uuid>,
    /// What the runs remember about audit.
    run: Option<AuditRun>,
    /// The sink writer's heartbeat.
    healthy_until: Option<DateTime<Utc>>,
    /// The records refused while the outbox was full.
    refused: u64,
    /// The queued records that count against the bound. Nothing drains this store.
    pending: i64,
    /// The current audit settings.
    config_version: Option<String>,
    /// The agent actions batches claimed, with the time of the claim.
    agent_batches: HashMap<(UserId, Uuid), DateTime<Utc>>,
    /// What each agent's bridge reported.
    agent_clients: HashMap<UserId, (AgentVersions, DateTime<Utc>)>,
    /// The queued copies of attachment bytes: the attachment of each object.
    copies: HashMap<AttachmentId, AttachmentId>,
    /// The conversation's `last_seq` when the rule first decided on it: the entries below it
    /// came before the trail, and seq is ordered under the conversation lock.
    first_seq: HashMap<ConversationId, i64>,
    /// The one-time backfill's row.
    pub(super) backfill: Option<BackfillState>,
}

impl AuditState {
    /// Whether the copy of the object's bytes is still queued.
    pub(super) fn copying(&self, object: AttachmentId) -> bool {
        self.copies.contains_key(&object)
    }

    /// The seq below which the conversation's messages came before the trail covered it.
    pub(super) fn pre_trail(&self, conversation: ConversationId, seq: i64) -> bool {
        let first = self.first_seq.get(&conversation);
        first.is_some_and(|first| seq < *first)
    }

    /// Since when the conversation is stored as recorded; `None` if it is not.
    pub(super) fn recorded_since(&self, conversation: ConversationId) -> Option<DateTime<Utc>> {
        let (state, since) = self.conversations.get(&conversation)?;
        state.recorded.then_some(*since)
    }
}

impl InMemoryTx {
    /// Sets the sink writer's heartbeat, as push-audit does.
    pub fn set_audit_heartbeat(&mut self, healthy_until: Option<DateTime<Utc>>) {
        self.work.audit.healthy_until = healthy_until;
    }

    /// The records refused while the outbox was full.
    pub fn audit_refused(&self) -> u64 {
        self.work.audit.refused
    }
}

#[async_trait]
impl AuditTx for InMemoryTx {
    async fn audit_members(&mut self, users: &[UserId]) -> DomainResult<Vec<AuditMember>> {
        Ok(users
            .iter()
            .map(|user| AuditMember {
                user: *user,
                owner: self.work.agent_owners.get(user).copied(),
                computer: self.work.session_computers.get(user).copied(),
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
        let Some(stored) = self.work.conversations.get(&conversation) else {
            return Err(missing("conversation"));
        };
        let last_seq = stored.last_seq;
        let audit = &mut self.work.audit;
        audit.first_seq.entry(conversation).or_insert(last_seq);
        let states = &mut audit.conversations;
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
    async fn queue_audit_record(
        &mut self,
        record: &AuditRecord,
        bound: Option<i64>,
    ) -> DomainResult<bool> {
        let text = encode_record(record)?;
        let audit = &mut self.work.audit;
        if let Some(bound) = bound {
            if audit.pending >= bound {
                audit.refused += 1;
                return Ok(false);
            }
            audit.pending += 1;
        }
        audit.last_id += 1;
        audit.outbox.push((audit.last_id, text));
        Ok(true)
    }

    async fn audit_sink_admits(&mut self, bound: i64) -> DomainResult<bool> {
        let audit = &self.work.audit;
        let healthy = audit.healthy_until.is_some_and(|until| until > Utc::now());
        Ok(healthy && audit.pending < bound)
    }

    async fn audit_sink_has_room(&mut self, bound: i64, records: i64) -> DomainResult<bool> {
        let audit = &self.work.audit;
        let healthy = audit.healthy_until.is_some_and(|until| until > Utc::now());
        Ok(healthy && audit.pending + records <= bound / 2)
    }

    async fn register_audit_config(
        &mut self,
        version: &str,
        _settings: &str,
    ) -> DomainResult<Option<Option<String>>> {
        let current = &mut self.work.audit.config_version;
        if current.as_deref() == Some(version) {
            return Ok(None);
        }
        Ok(Some(current.replace(version.to_string())))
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

    async fn mark_audit_computer_change(&mut self, event: Uuid) -> DomainResult<bool> {
        Ok(self.work.audit.computer_changes.insert(event))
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

    async fn audit_run(&mut self) -> DomainResult<Option<AuditRun>> {
        Ok(self.work.audit.run)
    }

    async fn audit_start(&mut self) -> DomainResult<AuditStart> {
        let audit = &self.work.audit;
        let recorded = audit
            .conversations
            .values()
            .any(|(state, _)| state.recorded);
        Ok(AuditStart {
            run: audit.run,
            recorded,
        })
    }

    async fn lock_audit_run(&mut self) -> DomainResult<Option<AuditRun>> {
        // A transaction of the in-memory store holds the whole store already.
        Ok(self.work.audit.run)
    }

    async fn begin_audit_on(&mut self, _at: DateTime<Utc>) -> DomainResult<()> {
        let generation = self.work.audit.run.map_or(0, |run| run.generation) + 1;
        self.work.audit.run = Some(AuditRun {
            enabled: true,
            generation,
            swept: false,
        });
        Ok(())
    }

    async fn claim_audit_off(&mut self, generation: i64, _at: DateTime<Utc>) -> DomainResult<bool> {
        let run = &mut self.work.audit.run;
        if run.is_some_and(|run| run.generation != generation) {
            return Ok(false);
        }
        *run = Some(AuditRun {
            enabled: false,
            generation,
            swept: false,
        });
        Ok(true)
    }

    async fn finish_audit_off(
        &mut self,
        generation: i64,
        _at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let audit = &mut self.work.audit;
        let recorded = audit
            .conversations
            .values()
            .any(|(state, _)| state.recorded);
        let Some(run) = audit.run.as_mut() else {
            return Ok(false);
        };
        if recorded || run.enabled || run.generation != generation {
            return Ok(false);
        }
        run.swept = true;
        Ok(true)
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

    async fn claim_agent_batch(
        &mut self,
        batch: Uuid,
        agent: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let batches = &mut self.work.audit.agent_batches;
        let keep_after = at - chrono::TimeDelta::days(1);
        batches.retain(|_, claimed| *claimed >= keep_after);
        Ok(batches.insert((agent, batch), at).is_none())
    }

    async fn report_agent_client(
        &mut self,
        agent: UserId,
        versions: &AgentVersions,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.agent_owners.contains_key(&agent) {
            return Err(missing("agent"));
        }
        let clients = &mut self.work.audit.agent_clients;
        clients.insert(agent, (versions.clone(), at));
        Ok(())
    }

    async fn queue_attachment_copy(
        &mut self,
        attachment: AttachmentId,
        _day: Day,
        _at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let encrypted =
            |record: &&BlobRecord| record.backend != "postgres" && record.envelope.is_some();
        let Some(record) = self
            .work
            .attachment_blobs
            .get(&attachment)
            .filter(encrypted)
        else {
            return Ok(false);
        };
        let object = record.object_id;
        self.work.audit.copies.entry(object).or_insert(attachment);
        Ok(true)
    }

    async fn finish_attachment_copy(&mut self, attachment: AttachmentId) -> DomainResult<bool> {
        let copies = &mut self.work.audit.copies;
        let before = copies.len();
        copies.retain(|_, queued| *queued != attachment);
        Ok(copies.len() < before)
    }
}
