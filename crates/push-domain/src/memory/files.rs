//! File metadata, storage limits and storage accounting of the in-memory store.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryStore, State, missing};
use crate::attachments::files::{
    AttachmentFileStore, AttachmentKind, FileMeta, FileUpload, ScanState,
};
use crate::attachments::{QUOTA_DAY, Quota, check_quota};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, UserId};
use crate::store::{Store, Tx};

/// The upload log of the quotas: `(user, at, received bytes, kind)`.
pub(super) type UploadLog = Vec<(UserId, DateTime<Utc>, u64, AttachmentKind)>;

/// What an upload adds to the daily image bytes: its bytes when it is an image, else none.
pub(super) fn daily_bytes(kind: AttachmentKind, bytes: u64) -> u64 {
    if kind == AttachmentKind::Image {
        bytes
    } else {
        0
    }
}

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
        self.attachment_uploads
            .retain(|(uploader, ..)| *uploader != user);
        self.close_sessions_of(user);
    }

    pub(super) fn storage_used(&self, user: UserId) -> u64 {
        let stored: u64 = self
            .attachments
            .values()
            .filter(|attachment| attachment.uploader == user)
            .map(|attachment| attachment.size)
            .sum();
        stored + self.sessions_size(user)
    }

    fn file_bytes_last_day(&self, user: UserId, now: DateTime<Utc>) -> u64 {
        self.attachment_uploads
            .iter()
            .filter(|(uploader, at, _, kind)| {
                *uploader == user && *kind == AttachmentKind::File && *at > now - QUOTA_DAY
            })
            .map(|(_, _, bytes, _)| bytes)
            .sum()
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
        check_quota(
            &self.quota_usage(attachment.uploader, now),
            quota,
            received_bytes,
            now,
        )
        .map_err(|retry_after_s| DomainError::RateLimited { retry_after_s })?;
        upload.check_limits(
            self.storage_used(attachment.uploader),
            self.file_bytes_last_day(attachment.uploader, now),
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
            ..
        } = upload;
        state
            .attachment_uploads
            .push((attachment.uploader, now, received_bytes, meta.kind));
        state.blob_intents.remove(&blob.object_id);
        state.attachment_blobs.insert(attachment.id, blob);
        attachment.file = meta;
        state.attachments.insert(attachment.id, attachment);
        tx.commit().await
    }

    async fn set_scan_state(
        &self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
    ) -> DomainResult<bool> {
        if !from.may_become(to) {
            return Ok(false);
        }
        let mut state = self.state.lock().await;
        match state.attachments.get_mut(&id) {
            Some(attachment) if attachment.file.scan_state == from => {
                attachment.file.scan_state = to;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
