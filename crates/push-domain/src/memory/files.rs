//! File metadata and storage accounting of the in-memory store.

use std::collections::HashMap;

use async_trait::async_trait;

use super::InMemoryStore;
use crate::attachments::files::{AttachmentFileStore, FileMeta, ScanState};
use crate::error::DomainResult;
use crate::ids::{AttachmentId, UserId};

/// File metadata by attachment. An entry of a deleted attachment is never read.
pub(super) type FileState = HashMap<AttachmentId, FileMeta>;

#[async_trait]
impl AttachmentFileStore for InMemoryStore {
    async fn storage_used(&self, user: UserId) -> DomainResult<u64> {
        let state = self.state.lock().await;
        Ok(state
            .attachments
            .values()
            .filter(|attachment| attachment.uploader == user)
            .map(|attachment| attachment.size)
            .sum())
    }

    async fn file_meta(&self, id: AttachmentId) -> DomainResult<Option<FileMeta>> {
        let state = self.state.lock().await;
        Ok(state
            .attachments
            .contains_key(&id)
            .then(|| state.files.get(&id).cloned().unwrap_or_default()))
    }

    async fn set_file_meta(&self, id: AttachmentId, meta: FileMeta) -> DomainResult<bool> {
        let mut state = self.state.lock().await;
        let exists = state.attachments.contains_key(&id);
        if exists {
            state.files.insert(id, meta);
        }
        Ok(exists)
    }

    async fn set_scan_state(&self, id: AttachmentId, scan: ScanState) -> DomainResult<bool> {
        let mut state = self.state.lock().await;
        let exists = state.attachments.contains_key(&id);
        if exists {
            state.files.entry(id).or_default().scan_state = scan;
        }
        Ok(exists)
    }
}
