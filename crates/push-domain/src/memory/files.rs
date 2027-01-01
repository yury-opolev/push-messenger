//! File metadata, storage limits and storage accounting of the in-memory store.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::{InMemoryStore, InMemoryTx, State, missing};
use crate::attachments::files::{
    AttachmentFileStore, AttachmentKind, FileMeta, FileUpload, ScanState, ScanTx,
};
use crate::attachments::{
    Attachment, BlobDeletion, QUOTA_DAY, QUOTA_HOUR, Quota, QuotaUsage, check_quota,
};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, UploadSessionId, UserId};
use crate::store::{Store, Tx};

/// A row of the upload log that the quotas are counted from.
#[derive(Debug, Clone)]
pub(super) struct Received {
    pub(super) user: UserId,
    pub(super) at: DateTime<Utc>,
    pub(super) bytes: u64,
    pub(super) kind: AttachmentKind,
    /// Whether it is an upload of its own: a chunk is not, its session is.
    pub(super) is_upload: bool,
    /// The session of a chunk that arrived in vain.
    pub(super) retry_of: Option<UploadSessionId>,
}

pub(super) type UploadLog = Vec<Received>;

impl State {
    /// Deletes the attachments, the upload log and the upload sessions of `user`.
    pub(super) fn delete_user_files(&mut self, user: UserId) {
        let ids: Vec<AttachmentId> = (self.attachments.values())
            .filter(|attachment| attachment.uploader == user)
            .map(|attachment| attachment.id)
            .collect();
        for id in ids {
            self.delete_attachment(id);
        }
        self.attachment_uploads.retain(|row| row.user != user);
        self.close_sessions_of(user);
    }

    pub(super) fn storage_used(&self, user: UserId) -> u64 {
        let stored: u64 = self
            .attachments
            .values()
            .filter(|attachment| attachment.uploader == user)
            .filter(|attachment| !self.scans.released(attachment.id))
            .map(|attachment| attachment.size)
            .sum();
        stored + self.sessions_size(user)
    }

    /// The rows of `user` in the last 24 hours, oldest first.
    pub(super) fn received(&self, user: UserId, now: DateTime<Utc>) -> Vec<&Received> {
        let mut rows: Vec<&Received> = (self.attachment_uploads.iter())
            .filter(|row| row.user == user && row.at > now - QUOTA_DAY)
            .collect();
        rows.sort_by_key(|row| row.at);
        rows
    }

    /// See [`AttachmentStore::quota_usage`](crate::AttachmentStore::quota_usage).
    pub(super) fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> QuotaUsage {
        let rows = self.received(user, now);
        let of_kind = |kind, row: &Received| if row.kind == kind { row.bytes } else { 0 };
        let day_log: Vec<(DateTime<Utc>, u64)> = (rows.iter())
            .filter(|row| row.is_upload)
            .map(|row| (row.at, of_kind(AttachmentKind::Image, row)))
            .collect();
        let hour = day_log.iter().filter(|(at, _)| *at > now - QUOTA_HOUR);
        QuotaUsage {
            uploads_last_hour: hour.clone().count() as u32,
            oldest_upload_in_hour: hour.map(|(at, _)| *at).next(),
            bytes_last_day: day_log.iter().map(|(_, bytes)| bytes).sum(),
            file_bytes_last_day: (rows.iter())
                .map(|row| of_kind(AttachmentKind::File, row))
                .sum(),
            day_log,
        }
    }

    /// Counts an upload of its own.
    pub(super) fn note_upload(
        &mut self,
        user: UserId,
        kind: AttachmentKind,
        bytes: u64,
        now: DateTime<Utc>,
    ) {
        self.attachment_uploads.push(Received {
            user,
            at: now,
            bytes,
            kind,
            is_upload: true,
            retry_of: None,
        });
    }

    /// Why `upload` may not be stored now, if it may not.
    fn refuse(
        &self,
        upload: &FileUpload,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let attachment = &upload.attachment;
        if !self.reservation_live(upload.blob.object_id) {
            return Err(missing("unexpired blob reservation"));
        }
        if !self.users.contains(&attachment.uploader) {
            return Err(missing("user"));
        }
        if self.deleted_users.contains_key(&attachment.uploader) {
            return Err(DomainError::UnknownDevice);
        }
        if self.attachments.contains_key(&attachment.id) {
            return Err(missing("unique attachment"));
        }
        let usage = self.quota_usage(attachment.uploader, now);
        if upload.session.is_none() {
            check_quota(&usage, quota, received_bytes, now)
                .map_err(|retry_after_s| DomainError::RateLimited { retry_after_s })?;
        }
        upload.check_limits(
            self.storage_used(attachment.uploader),
            usage.file_bytes_last_day,
        )
    }
}

#[async_trait]
impl AttachmentFileStore for InMemoryStore {
    async fn storage_used(&self, user: UserId) -> DomainResult<u64> {
        Ok(self.state.lock().await.storage_used(user))
    }

    async fn file_meta(&self, id: AttachmentId) -> DomainResult<Option<FileMeta>> {
        let state = self.state.lock().await;
        Ok(state
            .attachments
            .get(&id)
            .map(|attachment| attachment.file.clone()))
    }

    async fn put_file(
        &self,
        upload: FileUpload,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut tx = self.begin().await?;
        let state = &mut tx.work;
        if let Some(session) = upload.session {
            state.close_completed(session, upload.attachment.uploader)?;
        }
        state.refuse(&upload, quota, received_bytes, now)?;
        let FileUpload {
            mut attachment,
            blob,
            meta,
            session,
            ..
        } = upload;
        if session.is_none() {
            state.note_upload(attachment.uploader, meta.kind, received_bytes, now);
        }
        state.blob_intents.remove(&blob.object_id);
        state.attachment_blobs.insert(attachment.id, blob);
        attachment.file = meta;
        state.attachments.insert(attachment.id, attachment);
        tx.commit().await
    }

    async fn note_refused(
        &self,
        user: UserId,
        kind: AttachmentKind,
        bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        if !state.deleted_users.contains_key(&user) {
            state.note_upload(user, kind, bytes, now);
        }
        Ok(())
    }

    async fn set_scan_state(
        &self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        Ok(self.state.lock().await.set_scan(id, from, to, at).is_some())
    }

    async fn claim_pending_scans(
        &self,
        now: DateTime<Utc>,
        lease: TimeDelta,
        limit: u32,
    ) -> DomainResult<Vec<Attachment>> {
        let mut state = self.state.lock().await;
        let state = &mut *state;
        let mut waiting: Vec<&Attachment> = (state.attachments.values())
            .filter(|attachment| attachment.file.scan_state == ScanState::Pending)
            .filter(|attachment| {
                state
                    .scans
                    .leases
                    .get(&attachment.id)
                    .is_none_or(|until| *until <= now)
            })
            .collect();
        waiting.sort_by_key(|attachment| (attachment.created_at, attachment.id));
        waiting.truncate(limit.min(1000) as usize);
        let claimed: Vec<Attachment> = waiting.into_iter().cloned().collect();
        for attachment in &claimed {
            state.scans.leases.insert(attachment.id, now + lease);
        }
        Ok(claimed)
    }

    async fn release_quarantined(
        &self,
        scanned_before: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<AttachmentId>> {
        let mut state = self.state.lock().await;
        let due = state.scans.due(scanned_before, limit.min(1000) as usize);
        let due: Vec<AttachmentId> =
            due.into_iter()
                .filter(|id| {
                    state.attachments.get(id).is_some_and(|attachment| {
                        attachment.file.scan_state == ScanState::Quarantined
                    })
                })
                .collect();
        for id in &due {
            state.drop_bytes(*id);
            state.scans.released.insert(*id);
        }
        Ok(due)
    }
}

#[async_trait]
impl ScanTx for InMemoryTx {
    async fn set_scan_state(
        &mut self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<Option<Attachment>> {
        Ok(self.work.set_scan(id, from, to, at))
    }
}

/// What the scans keep beside the attachment rows: the leases of the files being scanned,
/// when each verdict came, and the files whose bytes were released.
#[derive(Debug, Clone, Default)]
pub(super) struct ScanBook {
    leases: HashMap<AttachmentId, DateTime<Utc>>,
    verdicts: HashMap<AttachmentId, DateTime<Utc>>,
    released: HashSet<AttachmentId>,
}

impl ScanBook {
    /// Whether the bytes of `id` were released.
    pub(super) fn released(&self, id: AttachmentId) -> bool {
        self.released.contains(&id)
    }

    /// Up to `limit` files, in id order, whose verdict came at or before `before` and whose
    /// bytes are not released yet.
    fn due(&self, before: DateTime<Utc>, limit: usize) -> Vec<AttachmentId> {
        let mut due: Vec<AttachmentId> = (self.verdicts.iter())
            .filter(|(id, at)| **at <= before && !self.released.contains(id))
            .map(|(id, _)| *id)
            .collect();
        due.sort();
        due.truncate(limit);
        due
    }
}

impl State {
    /// Moves the scan state of `id` from `from` to `to` when it still is `from` and may become it.
    fn set_scan(
        &mut self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> Option<Attachment> {
        let attachment = self.attachments.get_mut(&id)?;
        if attachment.file.scan_state != from || !from.may_become(to) {
            return None;
        }
        attachment.file.scan_state = to;
        self.scans.verdicts.insert(id, at);
        Some(attachment.clone())
    }

    /// Forgets the bytes of `id`: the stored object, and the record that points at it, which
    /// an object store keeps in the deletion queue until its object is gone.
    pub(super) fn drop_bytes(&mut self, id: AttachmentId) {
        self.attachment_data.remove(&id);
        self.attachment_data_created.remove(&id);
        let Some(record) = self.attachment_blobs.remove(&id) else {
            return;
        };
        if record.backend == "postgres" {
            self.attachment_data.remove(&record.object_id);
            self.attachment_data_created.remove(&record.object_id);
            return;
        }
        let deletion = BlobDeletion {
            object_id: record.object_id,
            backend: record.backend,
            attempts: 0,
            lease: Uuid::nil(),
        };
        let at = DateTime::<Utc>::MIN_UTC;
        self.blob_deletions
            .entry(record.object_id)
            .or_insert((deletion, at));
    }
}
