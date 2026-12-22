//! File metadata, storage limits and storage accounting of the in-memory store.

use std::collections::HashMap;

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

/// File metadata by attachment. An entry of a deleted attachment is never read.
pub(super) type FileState = HashMap<AttachmentId, FileMeta>;

/// The upload log of the quotas: `(user, at, received bytes, kind)`.
pub(super) type UploadLog = Vec<(UserId, DateTime<Utc>, u64, AttachmentKind)>;

impl State {
    fn storage_used(&self, user: UserId) -> u64 {
        self.attachments
            .values()
            .filter(|attachment| attachment.uploader == user)
            .map(|attachment| attachment.size)
            .sum()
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
            .contains_key(&id)
            .then(|| state.files.get(&id).cloned().unwrap_or_default()))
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
        state.refuse(&upload, quota, received_bytes, now)?;
        let FileUpload {
            attachment,
            blob,
            meta,
            ..
        } = upload;
        state
            .attachment_uploads
            .push((attachment.uploader, now, received_bytes, meta.kind));
        state.blob_intents.remove(&blob.object_id);
        state.attachment_blobs.insert(attachment.id, blob);
        state.files.insert(attachment.id, meta);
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
        let mut guard = self.state.lock().await;
        let state = &mut *guard;
        let alive = state.attachments.contains_key(&id);
        match state.files.get_mut(&id) {
            Some(meta) if alive && meta.scan_state == from => {
                meta.scan_state = to;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
