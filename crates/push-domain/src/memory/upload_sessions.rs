//! Resumable upload sessions of the in-memory store.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryStore, State, missing};
use crate::attachments::files::StorageLimit;
use crate::attachments::upload_sessions::{
    SessionLimits, UploadChunk, UploadSession, UploadSessionStore,
};
use crate::attachments::{BlobDeletion, BlobRecord};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, UploadSessionId, UserId};

/// The open sessions with their chunks in order.
pub(super) type Sessions = BTreeMap<UploadSessionId, (UploadSession, Vec<UploadChunk>)>;

/// How long a user whose open sessions are all taken waits to try again.
const SESSIONS_FULL_RETRY_S: u32 = 60;

impl State {
    /// The bytes the open sessions of `user` declare.
    pub(super) fn sessions_size(&self, user: UserId) -> u64 {
        self.sessions
            .values()
            .filter(|(session, _)| session.user == user)
            .map(|(session, _)| session.declared_size)
            .sum()
    }

    /// Whether a chunk of an open session is the object.
    pub(super) fn chunk_staged(&self, id: AttachmentId) -> bool {
        self.sessions
            .values()
            .flat_map(|(_, chunks)| chunks)
            .any(|chunk| chunk.blob.object_id == id)
    }

    /// Deletes the session and queues the objects of its chunks; whether it was there.
    pub(super) fn close_session(&mut self, id: UploadSessionId) -> bool {
        let Some((_, chunks)) = self.sessions.remove(&id) else {
            return false;
        };
        for BlobRecord {
            backend, object_id, ..
        } in chunks.into_iter().map(|chunk| chunk.blob)
        {
            let deletion = BlobDeletion {
                object_id,
                backend,
                attempts: 0,
                lease: uuid::Uuid::nil(),
            };
            let due = DateTime::<Utc>::MIN_UTC;
            self.blob_deletions
                .entry(object_id)
                .or_insert((deletion, due));
        }
        true
    }

    pub(super) fn close_sessions_of(&mut self, user: UserId) {
        let ids: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, (session, _))| session.user == user)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.close_session(id);
        }
    }

    /// Closes the session of `user` that a completed file replaces.
    pub(super) fn close_completed(
        &mut self,
        id: UploadSessionId,
        user: UserId,
    ) -> DomainResult<()> {
        let theirs = self
            .sessions
            .get(&id)
            .is_some_and(|(session, _)| session.user == user);
        if theirs && self.close_session(id) {
            return Ok(());
        }
        Err(DomainError::TargetNotFound)
    }

    fn check_new_session(
        &self,
        session: &UploadSession,
        limits: &SessionLimits,
    ) -> DomainResult<()> {
        let user = session.user;
        let open = self.sessions.values().filter(|(open, _)| open.user == user);
        if open.count() >= limits.max_open as usize {
            return Err(DomainError::RateLimited {
                retry_after_s: SESSIONS_FULL_RETRY_S,
            });
        }
        let used = self.storage_used(user);
        let fits = limits.storage.check_storage(used, session.declared_size);
        fits.map_err(|remaining| DomainError::StorageExceeded {
            limit: StorageLimit::Total,
            remaining,
        })
    }
}

#[async_trait]
impl UploadSessionStore for InMemoryStore {
    async fn open_session(
        &self,
        session: UploadSession,
        limits: SessionLimits,
        _now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let mut state = self.state.lock().await;
        if state.deleted_users.contains_key(&session.user) {
            return Err(DomainError::UnknownDevice);
        }
        state.check_new_session(&session, &limits)?;
        state.sessions.insert(session.id, (session, Vec::new()));
        Ok(())
    }

    async fn upload_session(
        &self,
        id: UploadSessionId,
    ) -> DomainResult<Option<(UploadSession, Vec<UploadChunk>)>> {
        Ok(self.state.lock().await.sessions.get(&id).cloned())
    }

    async fn add_chunk(&self, id: UploadSessionId, chunk: UploadChunk) -> DomainResult<bool> {
        let mut state = self.state.lock().await;
        let next = state
            .sessions
            .get(&id)
            .is_some_and(|(_, chunks)| chunks.len() == chunk.index as usize);
        if !next {
            return Ok(false);
        }
        if !state.reservation_live(chunk.blob.object_id) {
            return Err(missing("unexpired blob reservation"));
        }
        state.blob_intents.remove(&chunk.blob.object_id);
        state
            .sessions
            .entry(id)
            .and_modify(|(_, chunks)| chunks.push(chunk));
        Ok(true)
    }

    async fn close_session(&self, id: UploadSessionId) -> DomainResult<bool> {
        Ok(self.state.lock().await.close_session(id))
    }

    async fn expire_sessions(&self, now: DateTime<Utc>) -> DomainResult<u64> {
        let mut state = self.state.lock().await;
        let expired: Vec<_> = state
            .sessions
            .iter()
            .filter(|(_, (session, _))| session.expired(now))
            .map(|(id, _)| *id)
            .collect();
        let closed = expired.into_iter().filter(|id| state.close_session(*id));
        Ok(closed.count() as u64)
    }
}
