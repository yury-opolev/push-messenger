//! Image attachments (spec 2026-12-09 image attachments §3): uploads stored apart from
//! messages, claimed by one message when it is sent, and the upload quotas.
//!
//! An upload is stored by [`AttachmentStore::put`] and stays unclaimed until a send
//! claims it ([`Tx::claim_attachments`](crate::Tx::claim_attachments)) in the send's
//! transaction. An unclaimed upload expires after [`UPLOAD_TTL`] and is then deleted by
//! [`AttachmentStore::collect_garbage`].

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::clock::Clock;
use crate::conversations::{require_conversation, require_member};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, ConversationId, MessageId, UserId};
use crate::model::{Entry, EntryKind};
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// How long an upload may wait for the message that claims it.
pub const UPLOAD_TTL: TimeDelta = TimeDelta::hours(24);
/// The most attachments one message may carry.
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 4;
/// The window of the upload count quota.
pub const QUOTA_HOUR: TimeDelta = TimeDelta::hours(1);
/// The window of the received bytes quota.
pub const QUOTA_DAY: TimeDelta = TimeDelta::hours(24);

/// An upload's metadata. The bytes are read apart ([`AttachmentStore::data`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub id: AttachmentId,
    pub uploader: UserId,
    /// Set by the claim, with `message`, `claimed_at` and `ordinal`.
    pub conversation: Option<ConversationId>,
    pub message: Option<MessageId>,
    /// The position within the message, from 0.
    pub ordinal: i16,
    pub media_type: String,
    /// Bytes stored.
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// SHA-256 of the stored bytes.
    pub sha256: Vec<u8>,
    /// A small preview, carried inline with the message.
    pub thumbnail: Vec<u8>,
    pub created_at: DateTime<Utc>,
    pub claimed_at: Option<DateTime<Utc>>,
}

/// The upload limits of one user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    /// Uploads per rolling hour.
    pub uploads_per_hour: u32,
    /// Received bytes per rolling 24 hours.
    pub bytes_per_day: u64,
}

impl Default for Quota {
    /// 60 uploads per hour and 200 MiB per day.
    fn default() -> Self {
        Self {
            uploads_per_hour: 60,
            bytes_per_day: 200 * 1024 * 1024,
        }
    }
}

/// A user's recent uploads, from the upload log (deleting a message never resets it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaUsage {
    /// Uploads after `now - 1 h`.
    pub uploads_last_hour: u32,
    /// The oldest of those.
    pub oldest_upload_in_hour: Option<DateTime<Utc>>,
    /// Bytes received after `now - 24 h`.
    pub bytes_last_day: u64,
    /// Those uploads, `(at, bytes)`, oldest first.
    pub day_log: Vec<(DateTime<Utc>, u64)>,
}

/// What [`AttachmentStore::collect_garbage`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Expired unclaimed uploads.
    pub uploads: u64,
    /// Upload log rows older than 24 hours.
    pub log_rows: u64,
}

/// Where uploads and their bytes are kept. Every [`Store`](crate::Store) is one.
#[async_trait]
pub trait AttachmentStore: Send + Sync {
    /// Stores an unclaimed upload and its bytes and logs `received_bytes` for the quota, in
    /// one transaction holding the uploader's user lock, after checking [`check_quota`]
    /// on the uploader's usage at `now`. Over quota: `RateLimited` with the seconds until
    /// enough of the window frees. An uploader whose account is deleted: `UnknownDevice`.
    async fn put(
        &self,
        attachment: Attachment,
        data: Vec<u8>,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// The user's upload log at `now`.
    async fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> DomainResult<QuotaUsage>;
    /// The metadata of an upload, without its bytes.
    async fn get(&self, id: AttachmentId) -> DomainResult<Option<Attachment>>;
    /// The bytes of an upload.
    async fn data(&self, id: AttachmentId) -> DomainResult<Option<Vec<u8>>>;
    /// Deletes an upload and its bytes. A no-op for an unknown id.
    async fn delete(&self, id: AttachmentId) -> DomainResult<()>;
    /// Deletes unclaimed uploads created at or before `now - UPLOAD_TTL` and upload log
    /// rows at or before `now - 24 h`. With several replicas only one works at a time; the
    /// others delete nothing.
    async fn collect_garbage(&self, now: DateTime<Utc>) -> DomainResult<GcReport>;
}

/// Seconds from `now` until `at`, rounded up, at least 1.
fn seconds_until(at: DateTime<Utc>, now: DateTime<Utc>) -> u32 {
    let millis = (at - now).num_milliseconds();
    let seconds = (millis + 999).div_euclid(1000).max(1);
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

/// Whether one more upload of `received` bytes fits `quota`, given `usage` at `now`. If
/// not, the seconds until enough of the exceeded window frees (the longer wait when both
/// are exceeded), at least 1.
pub fn check_quota(
    usage: &QuotaUsage,
    quota: &Quota,
    received: u64,
    now: DateTime<Utc>,
) -> Result<(), u32> {
    let mut wait: Option<u32> = None;
    if usage.uploads_last_hour >= quota.uploads_per_hour {
        // One more fits once `uploads_last_hour - uploads_per_hour + 1` uploads have left
        // the hour: the wait is for the youngest of those.
        let excess = (usage.uploads_last_hour - quota.uploads_per_hour) as usize;
        let frees = usage
            .day_log
            .iter()
            .map(|(at, _)| *at)
            .filter(|at| *at > now - QUOTA_HOUR)
            .nth(excess)
            .or(usage.oldest_upload_in_hour)
            .map_or(now + QUOTA_HOUR, |at| at + QUOTA_HOUR);
        wait = Some(seconds_until(frees, now));
    }
    let wanted = usage.bytes_last_day.saturating_add(received);
    if wanted > quota.bytes_per_day {
        let excess = wanted - quota.bytes_per_day;
        let mut freed = 0u64;
        // An upload larger than the whole quota never fits: a full day, as a bound.
        let mut frees = now + QUOTA_DAY;
        for (at, bytes) in &usage.day_log {
            freed = freed.saturating_add(*bytes);
            if freed >= excess {
                frees = *at + QUOTA_DAY;
                break;
            }
        }
        let day_wait = seconds_until(frees, now);
        wait = Some(wait.map_or(day_wait, |hour_wait| hour_wait.max(day_wait)));
    }
    wait.map_or(Ok(()), Err)
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// The store of uploads and their bytes (it is the messaging store).
    pub fn attachment_store(&self) -> &impl AttachmentStore {
        &self.store
    }

    /// The attachments of these messages, by message, each in its order. A message without
    /// attachments has no key.
    pub async fn attachments_for(
        &self,
        messages: &[MessageId],
    ) -> DomainResult<HashMap<MessageId, Vec<Attachment>>> {
        if messages.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tx = self.store.begin().await?;
        let found = tx.attachments_of(messages).await?;
        tx.rollback().await?;
        let mut by_message: HashMap<MessageId, Vec<Attachment>> = HashMap::new();
        for attachment in found {
            if let Some(message) = attachment.message {
                by_message.entry(message).or_default().push(attachment);
            }
        }
        Ok(by_message)
    }

    /// The attachments these entries are delivered with, by the entry's own message id, in
    /// one read: a live message's own, and an edit's (with a body) those of the message it
    /// changes, which an edit never changes. Other entries have no key, nor do entries
    /// without attachments.
    pub async fn attachments_for_entries(
        &self,
        entries: &[Entry],
    ) -> DomainResult<HashMap<MessageId, Vec<Attachment>>> {
        let live = |entry: &&Entry| entry.deleted_at.is_none();
        let mut messages: Vec<MessageId> = entries
            .iter()
            .filter(live)
            .filter(|entry| entry.kind == EntryKind::Message)
            .map(|entry| entry.message_id)
            .collect();
        let edits: Vec<&Entry> = entries
            .iter()
            .filter(live)
            .filter(|entry| entry.kind == EntryKind::Edit && entry.body.is_some())
            .collect();
        if messages.is_empty() && edits.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tx = self.store.begin().await?;
        let targets: Vec<(ConversationId, i64)> = edits
            .iter()
            .filter_map(|edit| Some((edit.conversation_id, edit.target_seq?)))
            .collect();
        let target_ids: HashMap<(ConversationId, i64), MessageId> = if targets.is_empty() {
            HashMap::new()
        } else {
            tx.message_ids_at(&targets)
                .await?
                .into_iter()
                .map(|(conversation, seq, message)| ((conversation, seq), message))
                .collect()
        };
        messages.extend(target_ids.values().copied());
        let found = if messages.is_empty() {
            Vec::new()
        } else {
            tx.attachments_of(&messages).await?
        };
        tx.rollback().await?;
        let mut by_message: HashMap<MessageId, Vec<Attachment>> = HashMap::new();
        for attachment in found {
            if let Some(message) = attachment.message {
                by_message.entry(message).or_default().push(attachment);
            }
        }
        for edit in edits {
            let target = edit
                .target_seq
                .and_then(|seq| target_ids.get(&(edit.conversation_id, seq)));
            if let Some(attachments) = target.and_then(|target| by_message.get(target)) {
                let attachments = attachments.clone();
                by_message.insert(edit.message_id, attachments);
            }
        }
        let delivered: HashSet<MessageId> = entries.iter().map(|entry| entry.message_id).collect();
        by_message.retain(|message, _| delivered.contains(message));
        Ok(by_message)
    }

    /// The attachment a link may be issued for to `caller` (spec 2026-12-09 image
    /// attachments §3, "Links"): `message` exists and is not deleted, `caller` is or was a
    /// member who may see its seq, and `attachment` belongs to it. A conversation the
    /// caller is not a member of is `NotMember`; anything else is `TargetNotFound`.
    pub async fn attachment_link_target(
        &self,
        caller: UserId,
        message: MessageId,
        attachment: AttachmentId,
    ) -> DomainResult<Attachment> {
        let mut tx = self.store.begin().await?;
        let attachments = tx.attachments_of(&[message]).await?;
        // Only a message with attachments can be the target of a link; they name its
        // conversation.
        let conversation = attachments
            .first()
            .and_then(|first| first.conversation)
            .ok_or(DomainError::TargetNotFound)?;
        let entry = visible_message(&mut tx, caller, conversation, message).await?;
        tx.rollback().await?;
        entry.ok_or(DomainError::TargetNotFound)?;
        attachments
            .into_iter()
            .find(|found| found.id == attachment)
            .ok_or(DomainError::TargetNotFound)
    }

    /// An owner's scoped attachment link uses the agent's message visibility, not the
    /// owner's own memberships.
    pub async fn owner_attachment_link_target(
        &self,
        owner: UserId,
        agent: UserId,
        conversation: ConversationId,
        message: MessageId,
        attachment: AttachmentId,
    ) -> DomainResult<Attachment> {
        self.require_live_attachment_owner(owner, agent).await?;
        let target = self
            .attachment_link_target(agent, message, attachment)
            .await?;
        if target.conversation != Some(conversation) {
            return Err(DomainError::TargetNotFound);
        }
        Ok(target)
    }

    /// An owner download rechecks ownership as well as the agent's current visibility.
    pub async fn owner_download_target(
        &self,
        owner: UserId,
        agent: UserId,
        attachment: AttachmentId,
    ) -> DomainResult<Option<Attachment>> {
        match self.require_live_attachment_owner(owner, agent).await {
            Ok(()) => self.download_target(attachment, agent).await,
            Err(DomainError::AgentNotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn require_live_attachment_owner(
        &self,
        owner: UserId,
        agent: UserId,
    ) -> DomainResult<()> {
        self.require_owned(owner, agent).await?;
        let mut tx = self.store.begin().await?;
        let deleted = tx.is_user_deleted(owner).await?;
        tx.rollback().await?;
        if deleted {
            return Err(DomainError::AgentNotFound);
        }
        Ok(())
    }

    /// The attachment `user` may download: claimed by a message that is not deleted and
    /// that `user` may still see. `None` otherwise.
    pub async fn download_target(
        &self,
        attachment: AttachmentId,
        user: UserId,
    ) -> DomainResult<Option<Attachment>> {
        let Some(found) = self.store.get(attachment).await? else {
            return Ok(None);
        };
        let (Some(conversation), Some(message)) = (found.conversation, found.message) else {
            return Ok(None);
        };
        let mut tx = self.store.begin().await?;
        let visible = match visible_message(&mut tx, user, conversation, message).await {
            Ok(entry) => entry.is_some(),
            Err(DomainError::NotMember | DomainError::ConversationNotFound) => false,
            Err(error) => return Err(error),
        };
        tx.rollback().await?;
        Ok(visible.then_some(found))
    }
}

/// The message `message` of `conversation`, if `user` may see it and it is not deleted.
/// `ConversationNotFound` and `NotMember` as history answers them.
async fn visible_message<T: Tx>(
    tx: &mut T,
    user: UserId,
    conversation: ConversationId,
    message: MessageId,
) -> DomainResult<Option<Entry>> {
    let found = require_conversation(tx, conversation).await?;
    let member = require_member(tx, conversation, user).await?;
    let upper = member.visible_upper(found.last_seq);
    Ok(tx
        .entry_by_message_id(conversation, message)
        .await?
        .filter(|entry| {
            entry.kind == EntryKind::Message
                && entry.deleted_at.is_none()
                && (member.visible_from_seq..=upper).contains(&entry.seq)
        }))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap()
    }

    fn quota() -> Quota {
        Quota {
            uploads_per_hour: 3,
            bytes_per_day: 1_000,
        }
    }

    fn usage(log: &[(TimeDelta, u64)]) -> QuotaUsage {
        let day_log: Vec<(DateTime<Utc>, u64)> = log
            .iter()
            .map(|(ago, bytes)| (now() - *ago, *bytes))
            .collect();
        let hour: Vec<_> = day_log
            .iter()
            .filter(|(at, _)| *at > now() - QUOTA_HOUR)
            .collect();
        QuotaUsage {
            uploads_last_hour: hour.len() as u32,
            oldest_upload_in_hour: hour.first().map(|(at, _)| *at),
            bytes_last_day: day_log.iter().map(|(_, bytes)| bytes).sum(),
            day_log,
        }
    }

    #[test]
    fn an_upload_within_both_quotas_passes() {
        let usage = usage(&[(TimeDelta::minutes(30), 400), (TimeDelta::minutes(5), 100)]);
        assert_eq!(check_quota(&usage, &quota(), 500, now()), Ok(()));
        assert_eq!(
            check_quota(&QuotaUsage::default(), &quota(), 1_000, now()),
            Ok(())
        );
    }

    #[test]
    fn the_upload_over_the_hourly_count_waits_for_the_oldest_to_leave_the_hour() {
        let usage = usage(&[
            (TimeDelta::minutes(50), 1),
            (TimeDelta::minutes(20), 1),
            (TimeDelta::minutes(1), 1),
        ]);
        assert_eq!(check_quota(&usage, &quota(), 1, now()), Err(600));
    }

    #[test]
    fn far_over_the_hourly_count_waits_until_enough_uploads_leave_the_hour() {
        // 70 uploads in the hour, 10 s apart, the oldest 3 500 s ago; with room for 60,
        // the 11th oldest (3 400 s ago) must leave the hour before one more fits.
        let log: Vec<(TimeDelta, u64)> = (0..70)
            .map(|i| (TimeDelta::seconds(3_500 - i * 10), 1))
            .collect();
        let usage = usage(&log);
        let quota = Quota {
            uploads_per_hour: 60,
            bytes_per_day: 1_000_000,
        };
        assert_eq!(check_quota(&usage, &quota, 1, now()), Err(200));
    }

    #[test]
    fn the_upload_over_the_daily_bytes_waits_until_enough_bytes_leave_the_day() {
        let usage = usage(&[
            (TimeDelta::hours(23), 300),
            (TimeDelta::hours(20), 300),
            (TimeDelta::hours(2), 300),
        ]);
        // 900 + 100 fits exactly; 900 + 500 needs 400 bytes freed: the first two uploads.
        assert_eq!(check_quota(&usage, &quota(), 100, now()), Ok(()));
        assert_eq!(check_quota(&usage, &quota(), 500, now()), Err(4 * 3600));
    }

    #[test]
    fn both_quotas_exceeded_wait_for_the_longer() {
        let usage = usage(&[
            (TimeDelta::hours(23), 900),
            (TimeDelta::minutes(30), 1),
            (TimeDelta::minutes(20), 1),
            (TimeDelta::minutes(10), 1),
        ]);
        assert_eq!(check_quota(&usage, &quota(), 200, now()), Err(3600));
    }

    #[test]
    fn the_wait_is_rounded_up_and_at_least_one_second() {
        let almost = TimeDelta::hours(1) - TimeDelta::milliseconds(1);
        let usage = usage(&[(almost, 1), (almost, 1), (almost, 1)]);
        assert_eq!(check_quota(&usage, &quota(), 1, now()), Err(1));
        let usage = self::usage(&[
            (
                TimeDelta::seconds(59 * 60 + 30) + TimeDelta::milliseconds(500),
                1,
            ),
            (TimeDelta::minutes(1), 1),
            (TimeDelta::minutes(1), 1),
        ]);
        assert_eq!(check_quota(&usage, &quota(), 1, now()), Err(30));
    }

    #[test]
    fn an_upload_larger_than_the_daily_quota_waits_a_whole_day() {
        assert_eq!(
            check_quota(&QuotaUsage::default(), &quota(), 1_001, now()),
            Err(24 * 3600)
        );
    }
}
