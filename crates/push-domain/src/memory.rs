//! An in-memory [`Store`] for tests.
//!
//! Each transaction holds a store-wide lock and works on a copy of the state, so
//! transactions are fully serialised and rollback is free. Never begin a second
//! transaction while one is open in the same task: it would deadlock.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

use crate::attachments::{
    Attachment, AttachmentStore, BlobDeletion, BlobRecord, GcReport, QUOTA_DAY, QUOTA_HOUR, Quota,
    QuotaUsage, UPLOAD_TTL, check_quota,
};
use crate::calls::{CallHistoryRow, HistoryCursor};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, ClientMsgId, ConversationId, DeviceId, MessageId, UserId};
use crate::model::{
    AgentPolicy, AgentSettings, ContactState, ContentType, Conversation, ConversationFlags,
    ConversationKind, ConversationOverview, DeviceState, Entry, EntryKind, GroupPositions,
    InviteRecord, Member, OutgoingAction, OutgoingError, OutgoingKind, OutgoingState,
    PublisherOwner, Role, StoredTemplate, TemplateEvent, TemplateStatus,
};
use crate::store::{InsertOutcome, Store, Tx};
use crate::templates::TemplateRef;
use crate::validation::ValidationError;

fn missing(what: &str) -> DomainError {
    DomainError::Store(format!("foreign key violation: {what} does not exist"))
}

/// The CHECK constraints of `template_version`: a version is reviewed unless pending, and
/// has a change number exactly when approved or revoked.
fn check_template_status(template: &StoredTemplate) -> DomainResult<()> {
    let status = template.status;
    if (status == TemplateStatus::Pending) != template.reviewed_at.is_none() {
        return Err(DomainError::Store(format!(
            "check violation: a {} template {} a review time",
            status.as_str(),
            if template.reviewed_at.is_some() {
                "has"
            } else {
                "lacks"
            }
        )));
    }
    let listed = matches!(status, TemplateStatus::Approved | TemplateStatus::Revoked);
    if listed != template.change_seq.is_some() {
        return Err(DomainError::Store(format!(
            "check violation: a {} template {} a change number",
            status.as_str(),
            if listed { "lacks" } else { "has" }
        )));
    }
    Ok(())
}

/// A call history row and when its user hid it.
type HistoryEntry = (CallHistoryRow, Option<DateTime<Utc>>);

#[derive(Debug, Clone, Default)]
struct State {
    users: HashSet<UserId>,
    agent_owners: HashMap<UserId, UserId>,
    /// The last password reset message-svc heard of, per user.
    password_resets: HashMap<UserId, DateTime<Utc>>,
    devices: HashMap<DeviceId, DeviceRow>,
    contacts: HashMap<(UserId, UserId), ContactState>,
    /// Blocked rows whose owner could see the peer when blocking.
    sighted_blocks: HashSet<(UserId, UserId)>,
    /// Users who hide their presence.
    presence_hidden: HashSet<UserId>,
    invites: HashMap<String, InviteRecord>,
    conversations: HashMap<ConversationId, Conversation>,
    direct_index: HashMap<[u8; 32], ConversationId>,
    members: BTreeMap<(ConversationId, UserId), Member>,
    entries: BTreeMap<(ConversationId, i64), Entry>,
    client_ids: HashMap<(ConversationId, ClientMsgId), i64>,
    cursors: HashMap<(DeviceId, ConversationId), i64>,
    message_ids: HashMap<MessageId, (ConversationId, i64)>,
    publishers: HashMap<String, PublisherOwner>,
    templates: BTreeMap<TemplateRef, StoredTemplate>,
    /// The last change number of the template catalog handed out.
    template_change: i64,
    /// Every template event, oldest first.
    template_events: Vec<TemplateEvent>,
    /// Call history rows by `(user, call)`, with when the user hid them.
    call_history: BTreeMap<(UserId, Uuid), HistoryEntry>,
    /// Hidden or not, and when that last changed, by `(conversation, user)`.
    conversation_views: HashMap<(ConversationId, UserId), (bool, DateTime<Utc>)>,
    /// Users whose account was deleted, with when message-svc recorded it.
    deleted_users: HashMap<UserId, DateTime<Utc>>,
    /// When each contact row was last written (Postgres: `contact.updated_at`).
    contact_times: HashMap<(UserId, UserId), DateTime<Utc>>,
    agent_policies: HashMap<UserId, (AgentPolicy, DateTime<Utc>)>,
    /// Refused requests by `(requester, agent)`, with their release time.
    refusals: HashMap<(UserId, UserId), DateTime<Utc>>,
    /// Agents' outgoing requests: `(agent, peer, sent_at)`.
    agent_requests: Vec<(UserId, UserId, DateTime<Utc>)>,
    agent_settings: HashMap<UserId, (AgentSettings, DateTime<Utc>)>,
    outgoing: BTreeMap<Uuid, OutgoingAction>,
    /// Agents' actions: `(agent, kind, count, at)`.
    agent_actions: Vec<(UserId, OutgoingKind, u32, DateTime<Utc>)>,
    attachments: BTreeMap<AttachmentId, Attachment>,
    attachment_data: HashMap<AttachmentId, Vec<u8>>,
    attachment_data_created: BTreeMap<AttachmentId, DateTime<Utc>>,
    attachment_blobs: HashMap<AttachmentId, BlobRecord>,
    blob_deletions: HashMap<AttachmentId, (BlobDeletion, DateTime<Utc>)>,
    blob_intents: HashMap<AttachmentId, (bool, DateTime<Utc>)>,
    blob_repair_cursors: HashMap<String, (DateTime<Utc>, Option<String>)>,
    /// The upload log of the quotas: `(user, at, received bytes)`.
    attachment_uploads: Vec<(UserId, DateTime<Utc>, u64)>,
}

impl State {
    /// See [`AttachmentStore::quota_usage`].
    fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> QuotaUsage {
        let mut day_log: Vec<(DateTime<Utc>, u64)> = self
            .attachment_uploads
            .iter()
            .filter(|(uploader, at, _)| *uploader == user && *at > now - QUOTA_DAY)
            .map(|(_, at, bytes)| (*at, *bytes))
            .collect();
        day_log.sort_by_key(|(at, _)| *at);
        let hour: Vec<DateTime<Utc>> = day_log
            .iter()
            .map(|(at, _)| *at)
            .filter(|at| *at > now - QUOTA_HOUR)
            .collect();
        QuotaUsage {
            uploads_last_hour: hour.len() as u32,
            oldest_upload_in_hour: hour.first().copied(),
            bytes_last_day: day_log.iter().map(|(_, bytes)| bytes).sum(),
            day_log,
        }
    }

    fn delete_attachment(&mut self, id: AttachmentId) {
        self.attachments.remove(&id);
        self.attachment_data.remove(&id);
        self.attachment_data_created.remove(&id);
        if let Some(record) = self.attachment_blobs.remove(&id) {
            if record.backend != "postgres" {
                self.blob_deletions.entry(record.object_id).or_insert((
                    BlobDeletion {
                        object_id: record.object_id,
                        backend: record.backend,
                        attempts: 0,
                        lease: Uuid::nil(),
                    },
                    DateTime::<Utc>::MIN_UTC,
                ));
            } else {
                self.attachment_data.remove(&record.object_id);
                self.attachment_data_created.remove(&record.object_id);
            }
        }
    }
}

impl State {
    /// `template_version.change_seq` is UNIQUE: no other version may hold the number.
    /// The guard trigger of `template_version`: a version enters the catalog only with the
    /// counter's last number, taken by the same transaction.
    fn check_change_seq_last(&self, template: &StoredTemplate) -> DomainResult<()> {
        match template.change_seq {
            Some(change_seq) if change_seq != self.template_change => Err(DomainError::Store(
                format!("check violation: change number {change_seq} is not the last one taken"),
            )),
            _ => Ok(()),
        }
    }

    fn check_change_seq_unused(&self, template: &StoredTemplate) -> DomainResult<()> {
        let Some(change_seq) = template.change_seq else {
            return Ok(());
        };
        let taken = self.templates.values().any(|other| {
            other.template != template.template && other.change_seq == Some(change_seq)
        });
        if taken {
            return Err(DomainError::Store(format!(
                "unique violation: change number {change_seq} is taken"
            )));
        }
        Ok(())
    }

    fn first_live_message(
        &self,
        conversation: ConversationId,
        after: i64,
        up_to: i64,
        not_from: Option<UserId>,
    ) -> Option<i64> {
        if after >= up_to {
            return None;
        }
        self.entries
            .range((conversation, after + 1)..=(conversation, up_to))
            .map(|(_, entry)| entry)
            .find(|entry| {
                entry.kind == EntryKind::Message
                    && entry.deleted_at.is_none()
                    && not_from.is_none_or(|user| entry.sender_id != user)
            })
            .map(|entry| entry.seq)
    }

    fn delivered_seq(&self, conversation: ConversationId, user: UserId) -> i64 {
        self.cursors
            .iter()
            .filter(|((device, cursor_conversation), _)| {
                *cursor_conversation == conversation
                    && self.devices.get(device).is_some_and(|row| row.user == user)
            })
            .map(|(_, position)| *position)
            .max()
            .unwrap_or(0)
    }

    fn count_incoming_messages(
        &self,
        conversation: ConversationId,
        user: UserId,
        after: i64,
        up_to: i64,
        cap: u32,
    ) -> u32 {
        if after >= up_to {
            return 0;
        }
        self.entries
            .range((conversation, after + 1)..=(conversation, up_to))
            .map(|(_, entry)| entry)
            .filter(|entry| {
                entry.kind == EntryKind::Message
                    && entry.deleted_at.is_none()
                    && entry.sender_id != user
            })
            .take(cap as usize)
            .count() as u32
    }

    fn group_positions(
        &self,
        conversation: ConversationId,
        last_seq: i64,
    ) -> Option<GroupPositions> {
        self.members
            .values()
            .filter(|member| member.conversation_id == conversation && member.is_current())
            .map(|member| {
                let delivered_seq = self.delivered_seq(conversation, member.user_id);
                GroupPositions {
                    delivered: self.effective_position(
                        member,
                        last_seq,
                        delivered_seq.max(member.read_seq),
                    ),
                    read: self.effective_position(member, last_seq, member.read_seq),
                }
            })
            .reduce(|all, one| GroupPositions {
                delivered: all.delivered.min(one.delivered),
                read: all.read.min(one.read),
            })
    }

    /// See [`Tx::conversation_overviews`].
    fn overview(
        &self,
        conversation: &Conversation,
        member: &Member,
        unread_cap: u32,
    ) -> ConversationOverview {
        let id = conversation.id;
        let rows: Vec<&Member> = self
            .members
            .values()
            .filter(|row| row.conversation_id == id)
            .collect();
        // Sorted by user id (members is keyed by (ConversationId, UserId)); the contract requires it.
        let current = |admins_only: bool| -> Vec<UserId> {
            rows.iter()
                .filter(|row| row.is_current() && (!admins_only || row.role == Role::Admin))
                .map(|row| row.user_id)
                .collect()
        };
        let peer = (conversation.kind == ConversationKind::Direct)
            .then(|| rows.iter().find(|row| row.user_id != member.user_id))
            .flatten()
            .map(|peer| ((*peer).clone(), self.delivered_seq(id, peer.user_id)));
        let left_at = member
            .left_at_seq
            .and_then(|seq| self.entries.get(&(id, seq)).map(|entry| entry.server_ts));
        ConversationOverview {
            conversation: conversation.clone(),
            member: member.clone(),
            members: current(false),
            admins: current(true),
            peer,
            unread: self.count_incoming_messages(
                id,
                member.user_id,
                member.read_seq.max(member.visible_from_seq - 1),
                member.visible_upper(conversation.last_seq),
                unread_cap,
            ),
            group: (conversation.kind == ConversationKind::Group)
                .then(|| self.group_positions(id, conversation.last_seq))
                .flatten(),
            left_at,
        }
    }

    /// See [`Tx::group_positions`].
    fn effective_position(&self, member: &Member, last_seq: i64, position: i64) -> i64 {
        let upper = member.visible_upper(last_seq);
        let from = position.max(member.visible_from_seq - 1);
        if from >= upper {
            return upper;
        }
        self.first_live_message(member.conversation_id, from, upper, Some(member.user_id))
            .map_or(upper, |seq| seq - 1)
    }
}

#[derive(Debug, Clone, Copy)]
struct DeviceRow {
    user: UserId,
    revoked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryStore {
    state: Arc<Mutex<State>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug)]
pub struct InMemoryTx {
    guard: OwnedMutexGuard<State>,
    work: State,
    /// The state at [`Tx::savepoint`].
    saved: Option<State>,
}

#[async_trait]
impl Store for InMemoryStore {
    type Tx = InMemoryTx;

    async fn begin(&self) -> DomainResult<InMemoryTx> {
        let guard = Arc::clone(&self.state).lock_owned().await;
        let work = guard.clone();
        Ok(InMemoryTx {
            guard,
            work,
            saved: None,
        })
    }
}

#[async_trait]
impl Tx for InMemoryTx {
    async fn record_agent_owner(&mut self, agent: UserId, owner: UserId) -> DomainResult<bool> {
        if !self.work.users.contains(&agent) || !self.work.users.contains(&owner) || agent == owner
        {
            return Err(missing("agent or owner"));
        }
        match self.work.agent_owners.get(&agent) {
            Some(existing) if *existing != owner => {
                Err(DomainError::Store("agent owner mismatch".into()))
            }
            Some(_) => Ok(false),
            None => {
                self.work.agent_owners.insert(agent, owner);
                Ok(true)
            }
        }
    }
    async fn commit(self) -> DomainResult<()> {
        let InMemoryTx {
            mut guard, work, ..
        } = self;
        *guard = work;
        Ok(())
    }

    async fn rollback(self) -> DomainResult<()> {
        Ok(())
    }

    async fn savepoint(&mut self) -> DomainResult<()> {
        self.saved = Some(self.work.clone());
        Ok(())
    }

    async fn rollback_to_savepoint(&mut self) -> DomainResult<()> {
        let saved = self
            .saved
            .clone()
            .ok_or_else(|| DomainError::Store("no savepoint".into()))?;
        self.work = saved;
        Ok(())
    }

    async fn insert_user(&mut self, user: UserId) -> DomainResult<()> {
        self.work.users.insert(user);
        Ok(())
    }

    async fn user_exists(&mut self, user: UserId) -> DomainResult<bool> {
        Ok(self.work.users.contains(&user))
    }

    async fn record_password_reset(
        &mut self,
        user: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<DateTime<Utc>> {
        if !self.work.users.contains(&user) {
            return Err(missing("user"));
        }
        let latest = self.work.password_resets.entry(user).or_insert(at);
        *latest = (*latest).max(at);
        Ok(*latest)
    }

    async fn insert_device(&mut self, device: DeviceId, user: UserId) -> DomainResult<bool> {
        if let Some(row) = self.work.devices.get(&device) {
            return Ok(row.user == user && !row.revoked);
        }
        if !self.work.users.contains(&user) {
            return Err(missing("user"));
        }
        self.work.devices.insert(
            device,
            DeviceRow {
                user,
                revoked: false,
            },
        );
        Ok(true)
    }

    async fn revoke_device(&mut self, device: DeviceId) -> DomainResult<()> {
        if let Some(row) = self.work.devices.get_mut(&device) {
            row.revoked = true;
        }
        Ok(())
    }

    async fn device_user(&mut self, device: DeviceId) -> DomainResult<Option<UserId>> {
        Ok(self.work.devices.get(&device).map(|row| row.user))
    }

    async fn device_state(&mut self, device: DeviceId) -> DomainResult<Option<DeviceState>> {
        Ok(self.work.devices.get(&device).map(|row| DeviceState {
            user: row.user,
            active: !row.revoked,
            password_reset_at: self.work.password_resets.get(&row.user).copied(),
        }))
    }

    async fn device_owner(&mut self, device: DeviceId) -> DomainResult<Option<UserId>> {
        Ok(self
            .work
            .devices
            .get(&device)
            .filter(|row| !row.revoked)
            .map(|row| row.user))
    }

    async fn devices_of_user(&mut self, user: UserId) -> DomainResult<Vec<DeviceId>> {
        let mut devices: Vec<DeviceId> = self
            .work
            .devices
            .iter()
            .filter(|(_, row)| row.user == user && !row.revoked)
            .map(|(id, _)| *id)
            .collect();
        devices.sort();
        Ok(devices)
    }

    async fn lock_contact_pair(&mut self, _a: UserId, _b: UserId) -> DomainResult<()> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(())
    }

    async fn lock_users(&mut self, _users: &[UserId]) -> DomainResult<()> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(())
    }

    async fn get_contact(
        &mut self,
        owner: UserId,
        peer: UserId,
    ) -> DomainResult<Option<ContactState>> {
        Ok(self.work.contacts.get(&(owner, peer)).copied())
    }

    async fn put_contact(
        &mut self,
        owner: UserId,
        peer: UserId,
        state: ContactState,
    ) -> DomainResult<()> {
        if !self.work.users.contains(&owner) || !self.work.users.contains(&peer) {
            return Err(missing("user"));
        }
        self.work.contacts.insert((owner, peer), state);
        self.work.contact_times.insert((owner, peer), Utc::now());
        self.work.sighted_blocks.remove(&(owner, peer));
        Ok(())
    }

    async fn put_block(
        &mut self,
        owner: UserId,
        peer: UserId,
        sees_peer: bool,
    ) -> DomainResult<()> {
        self.put_contact(owner, peer, ContactState::Blocked).await?;
        if sees_peer {
            self.work.sighted_blocks.insert((owner, peer));
        }
        Ok(())
    }

    async fn delete_contact(&mut self, owner: UserId, peer: UserId) -> DomainResult<()> {
        self.work.contacts.remove(&(owner, peer));
        self.work.contact_times.remove(&(owner, peer));
        self.work.sighted_blocks.remove(&(owner, peer));
        Ok(())
    }

    async fn contacts_of(&mut self, owner: UserId) -> DomainResult<Vec<(UserId, ContactState)>> {
        Ok(self
            .work
            .contacts
            .iter()
            .filter(|((row_owner, _), _)| *row_owner == owner)
            .map(|((_, peer), state)| (*peer, *state))
            .collect())
    }

    async fn related_users(
        &mut self,
        user: UserId,
        candidates: &[UserId],
    ) -> DomainResult<Vec<UserId>> {
        let shared: HashSet<ConversationId> = self
            .work
            .members
            .keys()
            .filter(|(_, member)| *member == user)
            .map(|(conversation, _)| *conversation)
            .collect();
        let mut related: Vec<UserId> = candidates
            .iter()
            .copied()
            .filter(|candidate| *candidate != user)
            .filter(|candidate| {
                matches!(
                    self.work.contacts.get(&(user, *candidate)),
                    Some(state) if *state != ContactState::RequestedOut
                        && (*state != ContactState::Blocked
                            || self.work.sighted_blocks.contains(&(user, *candidate)))
                ) || self.work.members.keys().any(|(conversation, member)| {
                    member == candidate && shared.contains(conversation)
                })
            })
            .collect();
        related.sort();
        related.dedup();
        Ok(related)
    }

    async fn presence_hidden(&mut self, users: &[UserId]) -> DomainResult<Vec<UserId>> {
        let mut hidden: Vec<UserId> = users
            .iter()
            .copied()
            .filter(|user| self.work.presence_hidden.contains(user))
            .collect();
        hidden.sort();
        hidden.dedup();
        Ok(hidden)
    }

    async fn set_presence_hidden(&mut self, user: UserId, hidden: bool) -> DomainResult<()> {
        if hidden {
            if !self.work.users.contains(&user) {
                return Err(missing("user"));
            }
            self.work.presence_hidden.insert(user);
        } else {
            self.work.presence_hidden.remove(&user);
        }
        Ok(())
    }

    async fn insert_invite(&mut self, invite: InviteRecord) -> DomainResult<InsertOutcome> {
        if !self.work.users.contains(&invite.user_id) {
            return Err(missing("user"));
        }
        if self.work.invites.contains_key(&invite.code) {
            return Ok(InsertOutcome::Duplicate);
        }
        self.work.invites.insert(invite.code.clone(), invite);
        Ok(InsertOutcome::Inserted)
    }

    async fn lock_invite(&mut self, code: &str) -> DomainResult<Option<InviteRecord>> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(self.work.invites.get(code).cloned())
    }

    async fn update_invite(&mut self, invite: InviteRecord) -> DomainResult<()> {
        let stored =
            self.work.invites.get_mut(&invite.code).ok_or_else(|| {
                DomainError::Store("update of an invite that does not exist".into())
            })?;
        stored.uses = invite.uses;
        stored.revoked_at = invite.revoked_at;
        Ok(())
    }

    async fn find_direct(&mut self, key: [u8; 32]) -> DomainResult<Option<ConversationId>> {
        Ok(self.work.direct_index.get(&key).copied())
    }

    async fn insert_conversation(
        &mut self,
        conversation: Conversation,
    ) -> DomainResult<InsertOutcome> {
        if self.work.conversations.contains_key(&conversation.id) {
            return Err(DomainError::Store(
                "primary key violation: conversation already exists".into(),
            ));
        }
        if let Some(key) = conversation.direct_key {
            if self.work.direct_index.contains_key(&key) {
                return Ok(InsertOutcome::Duplicate);
            }
            self.work.direct_index.insert(key, conversation.id);
        }
        self.work
            .conversations
            .insert(conversation.id, conversation);
        Ok(InsertOutcome::Inserted)
    }

    async fn get_conversation(&mut self, id: ConversationId) -> DomainResult<Option<Conversation>> {
        Ok(self.work.conversations.get(&id).cloned())
    }

    async fn next_seq(&mut self, id: ConversationId, at: DateTime<Utc>) -> DomainResult<i64> {
        let conversation = self
            .work
            .conversations
            .get_mut(&id)
            .ok_or(DomainError::ConversationNotFound)?;
        conversation.last_seq += 1;
        conversation.updated_at = conversation.updated_at.max(at);
        Ok(conversation.last_seq)
    }

    async fn set_title(&mut self, id: ConversationId, title: String) -> DomainResult<()> {
        let conversation = self
            .work
            .conversations
            .get_mut(&id)
            .ok_or(DomainError::ConversationNotFound)?;
        conversation.title = Some(title);
        Ok(())
    }

    async fn insert_member(&mut self, member: Member) -> DomainResult<()> {
        if !self
            .work
            .conversations
            .contains_key(&member.conversation_id)
        {
            return Err(missing("conversation"));
        }
        if !self.work.users.contains(&member.user_id) {
            return Err(missing("user"));
        }
        self.work
            .members
            .insert((member.conversation_id, member.user_id), member);
        Ok(())
    }

    async fn get_member(
        &mut self,
        conversation: ConversationId,
        user: UserId,
    ) -> DomainResult<Option<Member>> {
        Ok(self.work.members.get(&(conversation, user)).cloned())
    }

    async fn members(&mut self, conversation: ConversationId) -> DomainResult<Vec<Member>> {
        Ok(self
            .work
            .members
            .values()
            .filter(|member| member.conversation_id == conversation)
            .cloned()
            .collect())
    }

    async fn memberships(&mut self, user: UserId) -> DomainResult<Vec<(Conversation, Member)>> {
        Ok(self
            .work
            .members
            .values()
            .filter(|member| member.user_id == user)
            .filter_map(|member| {
                self.work
                    .conversations
                    .get(&member.conversation_id)
                    .map(|conversation| (conversation.clone(), member.clone()))
            })
            .collect())
    }

    async fn raise_read_seq(
        &mut self,
        conversation: ConversationId,
        user: UserId,
        seq: i64,
    ) -> DomainResult<bool> {
        let member = self
            .work
            .members
            .get_mut(&(conversation, user))
            .ok_or(DomainError::NotMember)?;
        if seq > member.read_seq {
            member.read_seq = seq;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn lock_conversation_positions(
        &mut self,
        _conversation: ConversationId,
    ) -> DomainResult<()> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(())
    }

    async fn insert_entry(&mut self, entry: Entry) -> DomainResult<InsertOutcome> {
        if !self.work.conversations.contains_key(&entry.conversation_id) {
            return Err(missing("conversation"));
        }
        let key = (entry.conversation_id, entry.client_msg_id);
        if self.work.client_ids.contains_key(&key) {
            return Ok(InsertOutcome::Duplicate);
        }
        if self
            .work
            .entries
            .contains_key(&(entry.conversation_id, entry.seq))
        {
            return Err(DomainError::Store(
                "primary key violation: an entry with this seq already exists".into(),
            ));
        }
        if self.work.message_ids.contains_key(&entry.message_id) {
            return Err(DomainError::Store(
                "unique violation: message_id already exists".into(),
            ));
        }
        self.work
            .message_ids
            .insert(entry.message_id, (entry.conversation_id, entry.seq));
        self.work.client_ids.insert(key, entry.seq);
        self.work
            .entries
            .insert((entry.conversation_id, entry.seq), entry);
        Ok(InsertOutcome::Inserted)
    }

    async fn entry_by_client_id(
        &mut self,
        conversation: ConversationId,
        client_msg_id: ClientMsgId,
    ) -> DomainResult<Option<Entry>> {
        Ok(self
            .work
            .client_ids
            .get(&(conversation, client_msg_id))
            .and_then(|seq| self.work.entries.get(&(conversation, *seq)))
            .cloned())
    }

    async fn entry_by_message_id(
        &mut self,
        conversation: ConversationId,
        message_id: MessageId,
    ) -> DomainResult<Option<Entry>> {
        Ok(self
            .work
            .message_ids
            .get(&message_id)
            .filter(|(owner, _)| *owner == conversation)
            .and_then(|key| self.work.entries.get(key))
            .cloned())
    }

    async fn update_entry(&mut self, entry: Entry) -> DomainResult<()> {
        let stored = self
            .work
            .entries
            .get_mut(&(entry.conversation_id, entry.seq))
            .ok_or_else(|| DomainError::Store("update of an entry that does not exist".into()))?;
        // As the schema's message_card_answer check and message_answer_guard trigger.
        if stored.answer_seq.is_some() && entry.answer_seq != stored.answer_seq {
            return Err(DomainError::Store("a card's answer never changes".into()));
        }
        if let Some(answer_seq) = entry.answer_seq
            && (stored.content_type != ContentType::Rich || answer_seq <= stored.seq)
        {
            return Err(DomainError::Store(
                "only a card is answered, by a later entry".into(),
            ));
        }
        stored.body = entry.body;
        stored.edited_at = entry.edited_at;
        stored.edit_seq = entry.edit_seq;
        stored.deleted_at = entry.deleted_at;
        stored.answer_seq = entry.answer_seq;
        Ok(())
    }

    async fn message_ids_at(
        &mut self,
        targets: &[(ConversationId, i64)],
    ) -> DomainResult<Vec<(ConversationId, i64, MessageId)>> {
        Ok(targets
            .iter()
            .filter_map(|key| {
                self.work
                    .entries
                    .get(key)
                    .map(|entry| (key.0, key.1, entry.message_id))
            })
            .collect())
    }

    async fn erase_edit_bodies(
        &mut self,
        conversation: ConversationId,
        target_seq: i64,
    ) -> DomainResult<()> {
        for entry in self
            .work
            .entries
            .range_mut((conversation, i64::MIN)..=(conversation, i64::MAX))
            .map(|(_, entry)| entry)
            .filter(|entry| entry.kind == EntryKind::Edit && entry.target_seq == Some(target_seq))
        {
            entry.body = None;
        }
        Ok(())
    }

    async fn entries_after(
        &mut self,
        conversation: ConversationId,
        after: i64,
        up_to: i64,
        targets_from: i64,
        limit: u32,
    ) -> DomainResult<Vec<Entry>> {
        if after >= up_to {
            return Ok(Vec::new());
        }
        Ok(self
            .work
            .entries
            .range((conversation, after + 1)..=(conversation, up_to))
            .map(|(_, entry)| entry)
            .filter(|entry| {
                !matches!(entry.kind, EntryKind::Edit | EntryKind::Delete)
                    || entry.target_seq.is_none_or(|target| target >= targets_from)
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn count_incoming_messages(
        &mut self,
        conversation: ConversationId,
        user: UserId,
        after: i64,
        up_to: i64,
        cap: u32,
    ) -> DomainResult<u32> {
        Ok(self
            .work
            .count_incoming_messages(conversation, user, after, up_to, cap))
    }

    async fn first_live_message(
        &mut self,
        conversation: ConversationId,
        after: i64,
        up_to: i64,
        not_from: Option<UserId>,
    ) -> DomainResult<Option<i64>> {
        Ok(self
            .work
            .first_live_message(conversation, after, up_to, not_from))
    }

    async fn messages_before(
        &mut self,
        conversation: ConversationId,
        from: i64,
        before: i64,
        limit: u32,
    ) -> DomainResult<Vec<Entry>> {
        if from >= before {
            return Ok(Vec::new());
        }
        let mut page: Vec<Entry> = self
            .work
            .entries
            .range((conversation, from)..(conversation, before))
            .rev()
            .map(|(_, entry)| entry)
            .filter(|entry| matches!(entry.kind, EntryKind::Message | EntryKind::System))
            .take(limit as usize)
            .cloned()
            .collect();
        page.reverse();
        Ok(page)
    }

    async fn get_cursor(
        &mut self,
        device: DeviceId,
        conversation: ConversationId,
    ) -> DomainResult<Option<i64>> {
        Ok(self.work.cursors.get(&(device, conversation)).copied())
    }

    async fn create_cursor_if_absent(
        &mut self,
        device: DeviceId,
        conversation: ConversationId,
        seq: i64,
    ) -> DomainResult<()> {
        if !self.work.devices.contains_key(&device) {
            return Err(missing("device"));
        }
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        self.work
            .cursors
            .entry((device, conversation))
            .or_insert(seq);
        Ok(())
    }

    async fn raise_cursor(
        &mut self,
        device: DeviceId,
        conversation: ConversationId,
        seq: i64,
    ) -> DomainResult<bool> {
        if !self.work.devices.contains_key(&device) {
            return Err(missing("device"));
        }
        if !self.work.conversations.contains_key(&conversation) {
            return Err(missing("conversation"));
        }
        match self.work.cursors.get_mut(&(device, conversation)) {
            Some(position) if seq > *position => {
                *position = seq;
                Ok(true)
            }
            Some(_) => Ok(false),
            None => {
                self.work.cursors.insert((device, conversation), seq);
                Ok(true)
            }
        }
    }

    async fn delivered_seq(
        &mut self,
        conversation: ConversationId,
        user: UserId,
    ) -> DomainResult<i64> {
        Ok(self.work.delivered_seq(conversation, user))
    }

    async fn member_positions(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Vec<(Member, i64)>> {
        let state = &self.work;
        Ok(state
            .members
            .values()
            .filter(|member| member.conversation_id == conversation)
            .map(|member| {
                let delivered_seq = state.delivered_seq(conversation, member.user_id);
                (member.clone(), delivered_seq)
            })
            .collect())
    }

    async fn sync_positions(
        &mut self,
        user: UserId,
        device: DeviceId,
    ) -> DomainResult<Vec<(Conversation, Member, i64)>> {
        let state = &self.work;
        Ok(state
            .members
            .values()
            .filter(|member| member.user_id == user)
            .filter_map(|member| {
                let conversation = state.conversations.get(&member.conversation_id)?;
                let floor = member.visible_from_seq - 1;
                let position = state
                    .cursors
                    .get(&(device, conversation.id))
                    .map_or(floor, |position| (*position).max(floor));
                (position < member.visible_upper(conversation.last_seq))
                    .then(|| (conversation.clone(), member.clone(), position))
            })
            .collect())
    }

    async fn group_positions(
        &mut self,
        conversation: ConversationId,
        last_seq: i64,
    ) -> DomainResult<Option<GroupPositions>> {
        Ok(self.work.group_positions(conversation, last_seq))
    }

    async fn conversation_overviews(
        &mut self,
        user: UserId,
        changed_since: Option<DateTime<Utc>>,
        unread_cap: u32,
    ) -> DomainResult<Vec<ConversationOverview>> {
        let state = &self.work;
        Ok(state
            .members
            .values()
            .filter(|member| member.user_id == user)
            .filter_map(|member| {
                let conversation = state.conversations.get(&member.conversation_id)?;
                if changed_since.is_some_and(|since| conversation.updated_at <= since) {
                    return None;
                }
                Some(state.overview(conversation, member, unread_cap))
            })
            .collect())
    }

    async fn set_conversation_hidden(
        &mut self,
        conversation: ConversationId,
        user: UserId,
        hidden: bool,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        if !self.work.members.contains_key(&(conversation, user)) {
            return Err(missing("member"));
        }
        let was = self
            .work
            .conversation_views
            .get(&(conversation, user))
            .is_some_and(|(hidden, _)| *hidden);
        if was == hidden {
            return Ok(false);
        }
        self.work
            .conversation_views
            .insert((conversation, user), (hidden, at));
        Ok(true)
    }

    async fn unhide_conversation(
        &mut self,
        conversation: ConversationId,
        at: DateTime<Utc>,
    ) -> DomainResult<Vec<UserId>> {
        let mut shown = Vec::new();
        for ((id, user), view) in &mut self.work.conversation_views {
            if *id == conversation && view.0 {
                *view = (false, at);
                shown.push(*user);
            }
        }
        shown.sort();
        Ok(shown)
    }

    async fn conversation_flags(&mut self, user: UserId) -> DomainResult<Vec<ConversationFlags>> {
        let state = &self.work;
        Ok(state
            .members
            .keys()
            .filter(|(_, member)| *member == user)
            .filter_map(|(conversation, _)| {
                let found = state.conversations.get(conversation)?;
                if found.kind != ConversationKind::Direct {
                    return None;
                }
                let view = state.conversation_views.get(&(*conversation, user));
                let deleted = state
                    .members
                    .keys()
                    .filter(|(id, peer)| id == conversation && *peer != user)
                    .find_map(|(_, peer)| state.deleted_users.get(peer));
                let changed_at = match (view, deleted) {
                    (None, None) => return None,
                    (Some((_, at)), None) | (None, Some(at)) => *at,
                    (Some((_, viewed)), Some(deleted)) => (*viewed).max(*deleted),
                };
                Some(ConversationFlags {
                    conversation_id: *conversation,
                    hidden: view.is_some_and(|(hidden, _)| *hidden),
                    peer_deleted: deleted.is_some(),
                    changed_at,
                })
            })
            .collect())
    }

    async fn mark_user_deleted(&mut self, user: UserId, at: DateTime<Utc>) -> DomainResult<bool> {
        if !self.work.users.contains(&user) {
            return Err(missing("user"));
        }
        if self.work.deleted_users.contains_key(&user) {
            return Ok(false);
        }
        self.work.deleted_users.insert(user, at);
        Ok(true)
    }

    async fn direct_peers(&mut self, user: UserId) -> DomainResult<Vec<(ConversationId, UserId)>> {
        let state = &self.work;
        Ok(state
            .members
            .keys()
            .filter(|(conversation, member)| {
                *member == user
                    && state
                        .conversations
                        .get(conversation)
                        .is_some_and(|found| found.kind == ConversationKind::Direct)
            })
            .filter_map(|(conversation, _)| {
                state
                    .members
                    .keys()
                    .find(|(id, peer)| id == conversation && *peer != user)
                    .map(|(_, peer)| (*conversation, *peer))
            })
            .collect())
    }

    async fn is_user_deleted(&mut self, user: UserId) -> DomainResult<bool> {
        Ok(self.work.deleted_users.contains_key(&user))
    }

    async fn agent_policy(&mut self, agent: UserId) -> DomainResult<Option<AgentPolicy>> {
        Ok(self
            .work
            .agent_policies
            .get(&agent)
            .map(|(policy, _)| *policy))
    }

    async fn set_agent_policy(
        &mut self,
        agent: UserId,
        policy: AgentPolicy,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.agent_owners.contains_key(&agent) {
            return Err(missing("agent"));
        }
        self.work.agent_policies.insert(agent, (policy, at));
        Ok(())
    }

    async fn forget_agent(&mut self, agent: UserId) -> DomainResult<()> {
        self.work.agent_policies.remove(&agent);
        self.work.agent_requests.retain(|(row, _, _)| *row != agent);
        self.work.agent_settings.remove(&agent);
        self.work.outgoing.retain(|_, action| action.agent != agent);
        self.work.agent_actions.retain(|(row, ..)| *row != agent);
        Ok(())
    }

    async fn waiting_requests(
        &mut self,
        agent: UserId,
    ) -> DomainResult<Vec<(UserId, DateTime<Utc>)>> {
        let state = &self.work;
        let mut waiting: Vec<(UserId, DateTime<Utc>)> = state
            .contacts
            .iter()
            .filter(|((owner, _), row)| *owner == agent && **row == ContactState::RequestedIn)
            .map(|((owner, peer), _)| {
                let at = state.contact_times.get(&(*owner, *peer)).copied();
                (*peer, at.unwrap_or_default())
            })
            .collect();
        waiting.sort_by_key(|(peer, at)| (*at, *peer));
        Ok(waiting)
    }

    async fn waiting_in_count(&mut self, agent: UserId) -> DomainResult<u32> {
        Ok(self
            .work
            .contacts
            .iter()
            .filter(|((owner, _), row)| *owner == agent && **row == ContactState::RequestedIn)
            .count() as u32)
    }

    async fn outgoing_counts(&mut self, user: UserId) -> DomainResult<(u32, u32)> {
        let state = &self.work;
        let pending: Vec<UserId> = state
            .contacts
            .iter()
            .filter(|((owner, _), row)| *owner == user && **row == ContactState::RequestedOut)
            .map(|((_, peer), _)| *peer)
            .collect();
        let waiting = pending
            .iter()
            .filter(|peer| {
                state.agent_owners.contains_key(peer)
                    && state.contacts.get(&(**peer, user)) == Some(&ContactState::RequestedIn)
            })
            .count();
        Ok((pending.len() as u32, waiting as u32))
    }

    async fn put_refusal(
        &mut self,
        requester: UserId,
        agent: UserId,
        release_at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        if !self.work.users.contains(&requester) || !self.work.users.contains(&agent) {
            return Err(missing("user"));
        }
        if self.work.refusals.contains_key(&(requester, agent)) {
            return Ok(false);
        }
        self.work.refusals.insert((requester, agent), release_at);
        Ok(true)
    }

    async fn delete_refusal(&mut self, requester: UserId, agent: UserId) -> DomainResult<bool> {
        Ok(self.work.refusals.remove(&(requester, agent)).is_some())
    }

    async fn due_refusals(
        &mut self,
        now: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<(UserId, UserId)>> {
        let mut due: Vec<(DateTime<Utc>, UserId, UserId)> = self
            .work
            .refusals
            .iter()
            .filter(|(_, release_at)| **release_at <= now)
            .map(|((requester, agent), release_at)| (*release_at, *requester, *agent))
            .collect();
        due.sort();
        Ok(due
            .into_iter()
            .take(limit as usize)
            .map(|(_, requester, agent)| (requester, agent))
            .collect())
    }

    async fn log_agent_request(
        &mut self,
        agent: UserId,
        peer: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.users.contains(&agent) {
            return Err(missing("user"));
        }
        self.work.agent_requests.push((agent, peer, at));
        Ok(())
    }

    async fn agent_requests_since(
        &mut self,
        agent: UserId,
        since: DateTime<Utc>,
    ) -> DomainResult<(u32, Option<DateTime<Utc>>)> {
        let times: Vec<DateTime<Utc>> = self
            .work
            .agent_requests
            .iter()
            .filter(|(row, _, at)| *row == agent && *at >= since)
            .map(|(_, _, at)| *at)
            .collect();
        Ok((times.len() as u32, times.into_iter().min()))
    }

    async fn prune_agent_requests(&mut self, before: DateTime<Utc>) -> DomainResult<u64> {
        let count = self.work.agent_requests.len();
        self.work.agent_requests.retain(|(_, _, at)| *at >= before);
        Ok((count - self.work.agent_requests.len()) as u64)
    }

    async fn agent_settings(&mut self, agent: UserId) -> DomainResult<AgentSettings> {
        Ok(self
            .work
            .agent_settings
            .get(&agent)
            .map(|(settings, _)| *settings)
            .unwrap_or_default())
    }

    async fn set_agent_settings(
        &mut self,
        agent: UserId,
        settings: &AgentSettings,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.agent_owners.contains_key(&agent) {
            return Err(missing("agent"));
        }
        self.work.agent_settings.insert(agent, (*settings, at));
        Ok(())
    }

    async fn insert_outgoing(&mut self, action: &OutgoingAction) -> DomainResult<()> {
        if !self.work.users.contains(&action.agent) {
            return Err(missing("user"));
        }
        if self.work.outgoing.contains_key(&action.action_id) {
            return Err(DomainError::Store(
                "unique violation: outgoing action id".into(),
            ));
        }
        self.work.outgoing.insert(action.action_id, action.clone());
        Ok(())
    }

    async fn find_waiting_outgoing(
        &mut self,
        action: &OutgoingAction,
    ) -> DomainResult<Option<OutgoingAction>> {
        Ok(self
            .work
            .outgoing
            .values()
            .filter(|stored| stored.state == OutgoingState::Waiting && stored.same_as(action))
            .min_by_key(|stored| (stored.created_at, stored.action_id))
            .cloned())
    }

    async fn outgoing(&mut self, action_id: Uuid) -> DomainResult<Option<OutgoingAction>> {
        Ok(self.work.outgoing.get(&action_id).cloned())
    }

    async fn waiting_outgoing_count(&mut self, agent: UserId) -> DomainResult<u32> {
        Ok(self
            .work
            .outgoing
            .values()
            .filter(|action| action.agent == agent && action.state == OutgoingState::Waiting)
            .count() as u32)
    }

    async fn list_outgoing(
        &mut self,
        agent: UserId,
        resolved_since: Option<DateTime<Utc>>,
    ) -> DomainResult<Vec<OutgoingAction>> {
        let mut actions: Vec<OutgoingAction> = self
            .work
            .outgoing
            .values()
            .filter(|action| action.agent == agent)
            .filter(|action| {
                action.state == OutgoingState::Waiting
                    || resolved_since
                        .zip(action.resolved_at)
                        .is_some_and(|(since, resolved)| resolved >= since)
            })
            .cloned()
            .collect();
        actions.sort_by_key(|action| (action.created_at, action.action_id));
        Ok(actions)
    }

    async fn resolve_outgoing(
        &mut self,
        action_id: Uuid,
        from: OutgoingState,
        to: OutgoingState,
        error: Option<OutgoingError>,
        conversation: Option<ConversationId>,
        at: DateTime<Utc>,
    ) -> DomainResult<Option<OutgoingAction>> {
        let Some(action) = self.work.outgoing.get_mut(&action_id) else {
            return Ok(None);
        };
        if action.state != from {
            return Ok(None);
        }
        action.state = to;
        action.error = error;
        action.resolved_at = Some(at);
        if conversation.is_some() {
            action.conversation = conversation;
        }
        Ok(Some(action.clone()))
    }

    async fn approved_call_grant(
        &mut self,
        agent: UserId,
        callee: UserId,
        since: DateTime<Utc>,
    ) -> DomainResult<Option<Uuid>> {
        Ok(self
            .work
            .outgoing
            .values()
            .filter(|action| {
                action.agent == agent
                    && action.kind == OutgoingKind::Call
                    && action.target == Some(callee)
                    && action.state == OutgoingState::Approved
                    && action.used_at.is_none()
                    && action.resolved_at.is_some_and(|at| at >= since)
            })
            .min_by_key(|action| (action.resolved_at, action.action_id))
            .map(|action| action.action_id))
    }

    async fn use_outgoing(&mut self, action_id: Uuid, at: DateTime<Utc>) -> DomainResult<bool> {
        match self.work.outgoing.get_mut(&action_id) {
            Some(action) if action.used_at.is_none() => {
                action.used_at = Some(at);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn expire_outgoing(
        &mut self,
        before: DateTime<Utc>,
        at: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<OutgoingAction>> {
        let mut due: Vec<(DateTime<Utc>, Uuid)> = self
            .work
            .outgoing
            .values()
            .filter(|action| action.state == OutgoingState::Waiting && action.created_at <= before)
            .map(|action| (action.created_at, action.action_id))
            .collect();
        due.sort();
        due.truncate(limit as usize);
        let mut expired = Vec::with_capacity(due.len());
        for (_, id) in due {
            if let Some(action) = self.work.outgoing.get_mut(&id) {
                action.state = OutgoingState::Expired;
                action.resolved_at = Some(at);
                expired.push(action.clone());
            }
        }
        Ok(expired)
    }

    async fn prune_outgoing(&mut self, before: DateTime<Utc>) -> DomainResult<u64> {
        let count = self.work.outgoing.len();
        self.work.outgoing.retain(|_, action| {
            action.state == OutgoingState::Waiting
                || action.resolved_at.is_none_or(|resolved| resolved >= before)
        });
        Ok((count - self.work.outgoing.len()) as u64)
    }

    async fn log_agent_action(
        &mut self,
        agent: UserId,
        kind: OutgoingKind,
        count: u32,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        if !self.work.users.contains(&agent) {
            return Err(missing("user"));
        }
        self.work.agent_actions.push((agent, kind, count, at));
        Ok(())
    }

    async fn agent_actions_since(
        &mut self,
        agent: UserId,
        kind: OutgoingKind,
        since: DateTime<Utc>,
    ) -> DomainResult<(u32, Option<DateTime<Utc>>)> {
        let rows: Vec<(u32, DateTime<Utc>)> = self
            .work
            .agent_actions
            .iter()
            .filter(|(row, logged, _, at)| *row == agent && *logged == kind && *at >= since)
            .map(|(_, _, count, at)| (*count, *at))
            .collect();
        Ok((
            rows.iter().map(|(count, _)| *count).sum(),
            rows.iter().map(|(_, at)| *at).min(),
        ))
    }

    async fn prune_agent_actions(&mut self, before: DateTime<Utc>) -> DomainResult<u64> {
        let count = self.work.agent_actions.len();
        self.work.agent_actions.retain(|(.., at)| *at >= before);
        Ok((count - self.work.agent_actions.len()) as u64)
    }

    async fn message_counts(&mut self, user: UserId) -> DomainResult<Vec<(ConversationId, i64)>> {
        let state = &self.work;
        Ok(state
            .members
            .values()
            .filter(|member| member.user_id == user)
            .filter_map(|member| {
                let conversation = state.conversations.get(&member.conversation_id)?;
                let upper = member.visible_upper(conversation.last_seq);
                if upper < member.visible_from_seq {
                    return None;
                }
                let count = state
                    .entries
                    .range(
                        (member.conversation_id, member.visible_from_seq)
                            ..=(member.conversation_id, upper),
                    )
                    .filter(|(_, entry)| {
                        entry.kind == EntryKind::Message && entry.deleted_at.is_none()
                    })
                    .count() as i64;
                (count > 0).then_some((member.conversation_id, count))
            })
            .collect())
    }

    async fn is_agent(&mut self, user: UserId) -> DomainResult<bool> {
        Ok(self.work.agent_owners.contains_key(&user))
    }

    async fn agent_owner(&mut self, user: UserId) -> DomainResult<Option<UserId>> {
        Ok(self.work.agent_owners.get(&user).copied())
    }

    async fn template(&mut self, template: &TemplateRef) -> DomainResult<Option<StoredTemplate>> {
        Ok(self.work.templates.get(template).cloned())
    }

    async fn template_for_send(
        &mut self,
        template: &TemplateRef,
    ) -> DomainResult<Option<StoredTemplate>> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(self.work.templates.get(template).cloned())
    }

    async fn lock_template(
        &mut self,
        template: &TemplateRef,
    ) -> DomainResult<Option<StoredTemplate>> {
        // Every in-memory transaction already holds the store-wide lock.
        Ok(self.work.templates.get(template).cloned())
    }

    async fn insert_template(&mut self, template: StoredTemplate) -> DomainResult<InsertOutcome> {
        // Postgres checks the row's CHECK constraints before it looks for a conflict.
        check_template_status(&template)?;
        // So does the guard trigger, which runs before the insert.
        self.work.check_change_seq_last(&template)?;
        if self.work.templates.contains_key(&template.template) {
            return Ok(InsertOutcome::Duplicate);
        }
        self.work.check_change_seq_unused(&template)?;
        if !self
            .work
            .publishers
            .contains_key(&template.template.publisher)
        {
            return Err(missing("publisher"));
        }
        if template
            .submitted_by
            .is_some_and(|user| !self.work.users.contains(&user))
        {
            return Err(missing("user"));
        }
        self.work
            .templates
            .insert(template.template.clone(), template);
        Ok(InsertOutcome::Inserted)
    }

    async fn set_template_status(
        &mut self,
        template: &TemplateRef,
        status: TemplateStatus,
        at: DateTime<Utc>,
        change_seq: Option<i64>,
    ) -> DomainResult<()> {
        let stored = self
            .work
            .templates
            .get(template)
            .filter(|stored| stored.status.can_become(status))
            .ok_or_else(|| {
                DomainError::Store(format!(
                    "no template {template} whose status may become {}",
                    status.as_str()
                ))
            })?;
        let changed = StoredTemplate {
            status,
            reviewed_at: Some(at),
            change_seq,
            ..stored.clone()
        };
        check_template_status(&changed)?;
        self.work.check_change_seq_last(&changed)?;
        self.work.check_change_seq_unused(&changed)?;
        self.work
            .templates
            .insert(changed.template.clone(), changed);
        Ok(())
    }

    async fn next_template_change(&mut self) -> DomainResult<i64> {
        // Every in-memory transaction already holds the store-wide lock.
        self.work.template_change += 1;
        Ok(self.work.template_change)
    }

    async fn last_template_change(&mut self) -> DomainResult<i64> {
        Ok(self.work.template_change)
    }

    async fn templates_changed_since(
        &mut self,
        since: i64,
        limit: u32,
    ) -> DomainResult<Vec<StoredTemplate>> {
        let mut changed: Vec<StoredTemplate> = self
            .work
            .templates
            .values()
            .filter(|stored| {
                matches!(
                    stored.status,
                    TemplateStatus::Approved | TemplateStatus::Revoked
                ) && stored.change_seq.is_some_and(|seq| seq > since)
            })
            .cloned()
            .collect();
        changed.sort_by_key(|stored| stored.change_seq);
        changed.truncate(limit as usize);
        Ok(changed)
    }

    async fn templates_with_status(
        &mut self,
        status: Option<TemplateStatus>,
        limit: u32,
    ) -> DomainResult<Vec<StoredTemplate>> {
        let mut found: Vec<StoredTemplate> = self
            .work
            .templates
            .values()
            .filter(|stored| status.is_none_or(|status| stored.status == status))
            .cloned()
            .collect();
        // `templates` iterates in ref order, and the sort is stable: ties stay by ref.
        found.sort_by_key(|stored| std::cmp::Reverse(stored.submitted_at));
        found.truncate(limit as usize);
        Ok(found)
    }

    async fn pending_templates_of(&mut self, user: UserId) -> DomainResult<u32> {
        Ok(self
            .work
            .templates
            .values()
            .filter(|stored| {
                stored.status == TemplateStatus::Pending && stored.submitted_by == Some(user)
            })
            .count() as u32)
    }

    async fn claim_publisher(
        &mut self,
        publisher: &str,
        owner: PublisherOwner,
    ) -> DomainResult<PublisherOwner> {
        // Every in-memory transaction already holds the store-wide lock.
        if let Some(recorded) = self.work.publishers.get(publisher) {
            return Ok(*recorded);
        }
        if let PublisherOwner::User(user) = owner
            && !self.work.users.contains(&user)
        {
            return Err(missing("user"));
        }
        self.work.publishers.insert(publisher.to_owned(), owner);
        Ok(owner)
    }

    async fn insert_template_event(&mut self, event: TemplateEvent) -> DomainResult<()> {
        if !self.work.templates.contains_key(&event.template) {
            return Err(missing("template"));
        }
        self.work.template_events.push(event);
        Ok(())
    }

    async fn template_events(
        &mut self,
        template: &TemplateRef,
    ) -> DomainResult<Vec<TemplateEvent>> {
        Ok(self
            .work
            .template_events
            .iter()
            .filter(|event| event.template == *template)
            .cloned()
            .collect())
    }

    async fn insert_call_history(&mut self, rows: &[CallHistoryRow]) -> DomainResult<()> {
        for row in rows {
            if !self.work.users.contains(&row.user) || !self.work.users.contains(&row.peer) {
                return Err(missing("user"));
            }
        }
        for row in rows {
            self.work
                .call_history
                .entry((row.user, row.call_id))
                .or_insert_with(|| (row.clone(), None));
        }
        Ok(())
    }

    async fn call_history(
        &mut self,
        user: UserId,
        before: Option<HistoryCursor>,
        since: Option<HistoryCursor>,
        limit: u32,
    ) -> DomainResult<Vec<CallHistoryRow>> {
        let mut rows: Vec<CallHistoryRow> = self
            .work
            .call_history
            .values()
            .filter(|(row, hidden)| row.user == user && hidden.is_none())
            .map(|(row, _)| row)
            .filter(|row| before.is_none_or(|before| row.cursor() < before))
            .filter(|row| since.is_none_or(|since| row.cursor() > since))
            .cloned()
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.cursor()));
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn hide_call(
        &mut self,
        user: UserId,
        call: Uuid,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        match self.work.call_history.get_mut(&(user, call)) {
            Some((_, hidden @ None)) => {
                *hidden = Some(at);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn delete_call_history_before(
        &mut self,
        cutoff: DateTime<Utc>,
        batch: u32,
    ) -> DomainResult<u64> {
        let old: Vec<(UserId, Uuid)> = self
            .work
            .call_history
            .iter()
            .filter(|(_, (row, _))| row.ended_at < cutoff)
            .map(|(key, _)| *key)
            .take(batch as usize)
            .collect();
        for key in &old {
            self.work.call_history.remove(key);
        }
        Ok(old.len() as u64)
    }

    async fn claim_attachments(
        &mut self,
        ids: &[AttachmentId],
        uploader: UserId,
        conversation: ConversationId,
        message: MessageId,
        now: DateTime<Utc>,
    ) -> DomainResult<Vec<Attachment>> {
        let mut claimed = Vec::with_capacity(ids.len());
        for (ordinal, id) in ids.iter().enumerate() {
            let attachment = self
                .work
                .attachments
                .get_mut(id)
                .ok_or(ValidationError::Attachment("unknown attachment"))?;
            check_claim(attachment, uploader, now)?;
            attachment.conversation = Some(conversation);
            attachment.message = Some(message);
            attachment.ordinal = i16::try_from(ordinal)
                .map_err(|_| DomainError::Store("too many attachments".into()))?;
            attachment.claimed_at = Some(now);
            claimed.push(attachment.clone());
        }
        Ok(claimed)
    }

    async fn attachments_of(&mut self, messages: &[MessageId]) -> DomainResult<Vec<Attachment>> {
        let mut found: Vec<Attachment> = self
            .work
            .attachments
            .values()
            .filter(|attachment| {
                attachment
                    .message
                    .is_some_and(|message| messages.contains(&message))
            })
            .cloned()
            .collect();
        found.sort_by_key(|attachment| (attachment.message, attachment.ordinal));
        Ok(found)
    }

    async fn delete_message_attachments(&mut self, message: MessageId) -> DomainResult<()> {
        let ids: Vec<AttachmentId> = self
            .work
            .attachments
            .values()
            .filter(|attachment| attachment.message == Some(message))
            .map(|attachment| attachment.id)
            .collect();
        for id in ids {
            self.work.delete_attachment(id);
        }
        Ok(())
    }

    async fn delete_user_attachments(&mut self, user: UserId) -> DomainResult<()> {
        let ids: Vec<AttachmentId> = self
            .work
            .attachments
            .values()
            .filter(|attachment| attachment.uploader == user)
            .map(|attachment| attachment.id)
            .collect();
        for id in ids {
            self.work.delete_attachment(id);
        }
        self.work
            .attachment_uploads
            .retain(|(uploader, _, _)| *uploader != user);
        Ok(())
    }
}

/// Whether `uploader` may claim `attachment` at `now`.
fn check_claim(attachment: &Attachment, uploader: UserId, now: DateTime<Utc>) -> DomainResult<()> {
    let problem = if attachment.uploader != uploader {
        "not your upload"
    } else if attachment.message.is_some() {
        "already used"
    } else if attachment.created_at <= now - UPLOAD_TTL {
        "expired"
    } else {
        return Ok(());
    };
    Err(ValidationError::Attachment(problem).into())
}

#[async_trait]
impl crate::BlobStore for InMemoryStore {
    async fn put(
        &self,
        id: AttachmentId,
        mut body: crate::ByteStream,
        max_bytes: u64,
    ) -> DomainResult<u64> {
        let mut data = Vec::new();
        while let Some(part) = body.next().await {
            let part = part?;
            if (data.len() as u64).saturating_add(part.len() as u64) > max_bytes {
                return Err(missing("valid byte length"));
            }
            data.extend_from_slice(&part);
        }
        let mut state = self.state.lock().await;
        if state.attachment_data.contains_key(&id) {
            return Err(DomainError::Conflict);
        }
        let size = data.len() as u64;
        state.attachment_data.insert(id, data);
        state.attachment_data_created.insert(id, Utc::now());
        Ok(size)
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<std::ops::Range<u64>>,
    ) -> DomainResult<Option<crate::BlobRead>> {
        let state = self.state.lock().await;
        let Some(data) = state.attachment_data.get(&id) else {
            return Ok(None);
        };
        let size = data.len() as u64;
        let range = range.unwrap_or(0..size);
        if range.start > range.end || range.end > size {
            return Err(missing("valid byte range"));
        }
        let data = data[range.start as usize..range.end as usize].to_vec();
        let parts: Vec<_> = data
            .chunks(64 * 1024)
            .map(|part| Ok(part.to_vec().into()))
            .collect();
        Ok(Some(crate::BlobRead {
            body: Box::pin(futures_util::stream::iter(parts)),
            size: range.end - range.start,
            total_size: size,
        }))
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        state.attachment_data.remove(&id);
        state.attachment_data_created.remove(&id);
        Ok(())
    }

    async fn list(
        &self,
        before: DateTime<Utc>,
        page: Option<String>,
    ) -> DomainResult<crate::BlobPage> {
        let after = page
            .map(|value| Uuid::parse_str(&value))
            .transpose()
            .map_err(|_| missing("valid byte cursor"))?
            .unwrap_or(Uuid::nil());
        let state = self.state.lock().await;
        let entries: Vec<_> = state
            .attachment_data_created
            .range((
                std::ops::Bound::Excluded(AttachmentId(after)),
                std::ops::Bound::Unbounded,
            ))
            .take(256)
            .collect();
        let next = entries
            .last()
            .filter(|_| entries.len() == 256)
            .map(|(id, _)| id.0.to_string());
        let ids = entries
            .into_iter()
            .filter(|(_, at)| **at < before)
            .map(|(id, _)| *id)
            .collect();
        Ok(crate::BlobPage { ids, next })
    }
}

#[async_trait]
impl AttachmentStore for InMemoryStore {
    async fn reserve_blob(&self, object_id: AttachmentId) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        if state.blob_intents.contains_key(&object_id)
            || state.attachments.contains_key(&object_id)
            || state
                .attachment_blobs
                .values()
                .any(|b| b.object_id == object_id)
            || state.blob_deletions.contains_key(&object_id)
        {
            return Err(DomainError::Conflict);
        }
        state
            .blob_intents
            .insert(object_id, (true, Utc::now() + chrono::TimeDelta::hours(1)));
        Ok(())
    }

    async fn claim_orphan(&self, object_id: AttachmentId) -> DomainResult<bool> {
        let mut state = self.state.lock().await;
        if state.attachments.contains_key(&object_id)
            || state
                .attachment_blobs
                .values()
                .any(|b| b.object_id == object_id)
            || state.blob_deletions.contains_key(&object_id)
            || state
                .blob_intents
                .get(&object_id)
                .is_some_and(|(uploading, until)| *uploading && *until > Utc::now())
        {
            return Ok(false);
        }
        state.blob_intents.insert(object_id, (false, Utc::now()));
        Ok(true)
    }

    async fn finish_orphan(&self, object_id: AttachmentId) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        if state
            .blob_intents
            .get(&object_id)
            .is_some_and(|(uploading, _)| !uploading)
        {
            state.blob_intents.remove(&object_id);
        }
        Ok(())
    }

    async fn repair_cursor(
        &self,
        backend: &str,
        now: DateTime<Utc>,
    ) -> DomainResult<(DateTime<Utc>, Option<String>)> {
        Ok(self
            .state
            .lock()
            .await
            .blob_repair_cursors
            .get(backend)
            .cloned()
            .unwrap_or((now - chrono::TimeDelta::hours(24), None)))
    }

    async fn save_repair_cursor(
        &self,
        backend: &str,
        cutoff: DateTime<Utc>,
        cursor: Option<String>,
    ) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        if cursor.is_none() {
            state.blob_repair_cursors.remove(backend);
        } else {
            state
                .blob_repair_cursors
                .insert(backend.into(), (cutoff, cursor));
        }
        Ok(())
    }

    async fn put(
        &self,
        attachment: Attachment,
        blob: BlobRecord,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut tx = self.begin().await?;
        let state = &mut tx.work;
        if !state
            .blob_intents
            .get(&blob.object_id)
            .is_some_and(|(uploading, until)| *uploading && *until > Utc::now())
        {
            return Err(missing("unexpired blob reservation"));
        }
        if !state.users.contains(&attachment.uploader) {
            return Err(missing("user"));
        }
        if state.deleted_users.contains_key(&attachment.uploader) {
            return Err(DomainError::UnknownDevice);
        }
        if state.attachments.contains_key(&attachment.id) {
            return Err(missing("unique attachment"));
        }
        check_quota(
            &state.quota_usage(attachment.uploader, now),
            quota,
            received_bytes,
            now,
        )
        .map_err(|retry_after_s| DomainError::RateLimited { retry_after_s })?;
        state
            .attachment_uploads
            .push((attachment.uploader, now, received_bytes));
        state.blob_intents.remove(&blob.object_id);
        state.attachment_blobs.insert(attachment.id, blob);
        state.attachments.insert(attachment.id, attachment);
        tx.commit().await
    }

    async fn blob_record(&self, id: AttachmentId) -> DomainResult<Option<BlobRecord>> {
        let state = self.state.lock().await;
        Ok(state.attachments.get(&id).map(|_| {
            state
                .attachment_blobs
                .get(&id)
                .cloned()
                .unwrap_or_else(|| BlobRecord::postgres(id))
        }))
    }

    async fn replace_blob(
        &self,
        id: AttachmentId,
        expected: BlobRecord,
        replacement: BlobRecord,
    ) -> DomainResult<bool> {
        let mut state = self.state.lock().await;
        if !state.attachments.contains_key(&id)
            || state
                .attachment_blobs
                .get(&id)
                .cloned()
                .unwrap_or_else(|| BlobRecord::postgres(id))
                != expected
        {
            return Ok(false);
        }
        if (expected.object_id != replacement.object_id || expected.backend != replacement.backend)
            && !state
                .blob_intents
                .get(&replacement.object_id)
                .is_some_and(|(uploading, until)| *uploading && *until > Utc::now())
        {
            return Err(missing("unexpired blob reservation"));
        }
        if expected.object_id != replacement.object_id || expected.backend != replacement.backend {
            if expected.backend == "postgres" {
                state.attachment_data.remove(&expected.object_id);
                state.attachment_data_created.remove(&expected.object_id);
            } else {
                state.blob_deletions.insert(
                    expected.object_id,
                    (
                        BlobDeletion {
                            object_id: expected.object_id,
                            backend: expected.backend,
                            attempts: 0,
                            lease: Uuid::nil(),
                        },
                        DateTime::<Utc>::MIN_UTC,
                    ),
                );
            }
        }
        state.blob_intents.remove(&replacement.object_id);
        state.attachment_blobs.insert(id, replacement);
        Ok(true)
    }

    async fn scan_attachments(
        &self,
        after: Option<AttachmentId>,
        limit: u32,
    ) -> DomainResult<Vec<Attachment>> {
        Ok(self
            .state
            .lock()
            .await
            .attachments
            .values()
            .filter(|a| after.is_none_or(|id| a.id > id))
            .take(limit.min(1000) as usize)
            .cloned()
            .collect())
    }

    async fn claim_blob_deletions(
        &self,
        now: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<BlobDeletion>> {
        let mut state = self.state.lock().await;
        let mut result = Vec::new();
        for (deletion, next) in state
            .blob_deletions
            .values_mut()
            .filter(|(_, next)| *next <= now)
            .take(limit.min(1000) as usize)
        {
            deletion.attempts = deletion.attempts.saturating_add(1);
            deletion.lease = Uuid::new_v4();
            *next = now + chrono::TimeDelta::minutes(5);
            result.push(deletion.clone());
        }
        Ok(result)
    }

    async fn finish_blob_deletion(
        &self,
        deletion: BlobDeletion,
        success: bool,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        let Some((current, next)) = state.blob_deletions.get_mut(&deletion.object_id) else {
            return Ok(());
        };
        if current.lease != deletion.lease {
            return Ok(());
        }
        if success {
            state.blob_deletions.remove(&deletion.object_id);
        } else {
            *next = now + chrono::TimeDelta::seconds(1_i64 << deletion.attempts.min(12));
        }
        Ok(())
    }

    async fn blob_referenced(&self, object_id: AttachmentId) -> DomainResult<bool> {
        let state = self.state.lock().await;
        Ok(state.attachments.contains_key(&object_id)
            || state
                .attachment_blobs
                .values()
                .any(|b| b.object_id == object_id)
            || state.blob_deletions.contains_key(&object_id))
    }

    async fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> DomainResult<QuotaUsage> {
        Ok(self.state.lock().await.quota_usage(user, now))
    }

    async fn get(&self, id: AttachmentId) -> DomainResult<Option<Attachment>> {
        Ok(self.state.lock().await.attachments.get(&id).cloned())
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        self.state.lock().await.delete_attachment(id);
        Ok(())
    }

    async fn collect_garbage(&self, now: DateTime<Utc>) -> DomainResult<GcReport> {
        let mut state = self.state.lock().await;
        let expired: Vec<AttachmentId> = state
            .attachments
            .values()
            .filter(|attachment| {
                attachment.claimed_at.is_none() && attachment.created_at <= now - UPLOAD_TTL
            })
            .map(|attachment| attachment.id)
            .collect();
        for id in &expired {
            state.delete_attachment(*id);
        }
        let before = state.attachment_uploads.len();
        state.blob_intents.retain(|_, (uploading, until)| {
            !*uploading || *until >= Utc::now() - chrono::TimeDelta::hours(24)
        });
        state
            .attachment_uploads
            .retain(|(_, at, _)| *at > now - QUOTA_DAY);
        Ok(GcReport {
            uploads: expired.len() as u64,
            log_rows: (before - state.attachment_uploads.len()) as u64,
        })
    }
}
