//! Resumable file uploads (docs/attachments.md): a session declares the size and the SHA-256 of
//! a file, takes it in chunks of one fixed size in order, and completes it into an attachment.
//!
//! Every chunk but the last is exactly the chunk size, so the offset of a session is the number
//! of stored chunks times the chunk size. The state machine here is pure; the stores keep the
//! rows. A session holds its declared size against the storage quota of its user until it is
//! completed, aborted or expired.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::BlobRecord;
use super::files::StorageQuota;
use crate::error::DomainResult;
use crate::ids::{UploadSessionId, UserId};

/// The limits a new session must pass, together with its insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    /// The open sessions one user may hold.
    pub max_open: u32,
    pub storage: StorageQuota,
}

/// An open upload session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadSession {
    pub id: UploadSessionId,
    pub user: UserId,
    /// The size of the whole file.
    pub declared_size: u64,
    /// The SHA-256 of the whole file.
    pub sha256: Vec<u8>,
    /// The size of every chunk but the last.
    pub chunk_size: u64,
    /// The name the sender gave, before cleaning.
    pub file_name: String,
    pub declared_type: String,
    pub expires_at: DateTime<Utc>,
}

/// A stored chunk: its position, its size, its digest and the staged object that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadChunk {
    pub index: u32,
    pub size: u64,
    pub sha256: Vec<u8>,
    pub blob: BlobRecord,
}

/// Why a chunk is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkRefusal {
    /// The session is expired.
    Expired,
    /// The chunk does not start where the session is; `current` is where it does.
    OutOfOrder { current: u64 },
    /// The chunk is not the size the session expects at this offset.
    WrongLength { expected: u64 },
}

impl UploadSession {
    /// Whether the session ended by time at `now`.
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        now >= self.expires_at
    }

    /// How many chunks the whole file is.
    pub fn chunk_count(&self) -> u64 {
        self.declared_size.div_ceil(self.chunk_size.max(1))
    }

    /// The bytes the session holds when `stored` chunks are stored.
    pub fn offset(&self, stored: u32) -> u64 {
        u64::from(stored)
            .saturating_mul(self.chunk_size)
            .min(self.declared_size)
    }

    /// Whether every byte of the file is stored.
    pub fn complete(&self, stored: u32) -> bool {
        self.offset(stored) == self.declared_size
    }

    /// The index a chunk of `length` bytes at `offset` takes when `stored` chunks are stored.
    pub fn next_index(
        &self,
        stored: u32,
        offset: u64,
        length: u64,
        now: DateTime<Utc>,
    ) -> Result<u32, ChunkRefusal> {
        if self.expired(now) {
            return Err(ChunkRefusal::Expired);
        }
        let current = self.offset(stored);
        if offset != current || self.complete(stored) {
            return Err(ChunkRefusal::OutOfOrder { current });
        }
        let expected = self.chunk_size.min(self.declared_size - current);
        if length != expected {
            return Err(ChunkRefusal::WrongLength { expected });
        }
        Ok(stored)
    }
}

/// Upload sessions and their chunks. Every [`Store`](crate::Store) is one.
#[async_trait]
pub trait UploadSessionStore: Send + Sync {
    /// Opens `session` under the user's lock when they hold fewer than the open sessions the
    /// limits allow and its declared size fits their storage, which open sessions count against.
    async fn open_session(
        &self,
        session: UploadSession,
        limits: SessionLimits,
        now: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// The session and its chunks in order. `None` when it does not exist.
    async fn upload_session(
        &self,
        id: UploadSessionId,
    ) -> DomainResult<Option<(UploadSession, Vec<UploadChunk>)>>;
    /// Adds `chunk` when it is the next one of the session, taking the reservation of its
    /// object. `false` when another chunk took its place or the session is gone: the object
    /// stays the caller's to discard.
    async fn add_chunk(&self, id: UploadSessionId, chunk: UploadChunk) -> DomainResult<bool>;
    /// Deletes the session and its chunks, queueing their objects for deletion. `false` when
    /// it does not exist.
    async fn close_session(&self, id: UploadSessionId) -> DomainResult<bool>;
    /// Closes the sessions that are expired at `now`; how many.
    async fn expire_sessions(&self, now: DateTime<Utc>) -> DomainResult<u64>;
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + seconds, 0).unwrap()
    }

    fn session(declared_size: u64, chunk_size: u64) -> UploadSession {
        UploadSession {
            id: UploadSessionId::new(),
            user: UserId::new(),
            declared_size,
            sha256: vec![1; 32],
            chunk_size,
            file_name: "report.pdf".into(),
            declared_type: String::new(),
            expires_at: at(100),
        }
    }

    #[test]
    fn a_file_is_as_many_chunks_as_fill_it() {
        assert_eq!(session(10, 4).chunk_count(), 3);
        assert_eq!(session(8, 4).chunk_count(), 2);
        assert_eq!(session(1, 4).chunk_count(), 1);
    }

    #[test]
    fn the_offset_is_the_stored_chunks_and_never_passes_the_file() {
        let session = session(10, 4);
        assert_eq!(session.offset(0), 0);
        assert_eq!(session.offset(2), 8);
        assert_eq!(session.offset(3), 10);
        assert!(!session.complete(2));
        assert!(session.complete(3));
    }

    #[test]
    fn the_next_chunk_takes_the_next_index() {
        let session = session(10, 4);
        assert_eq!(session.next_index(0, 0, 4, at(0)), Ok(0));
        assert_eq!(session.next_index(2, 8, 2, at(0)), Ok(2));
    }

    #[test]
    fn a_chunk_out_of_order_is_told_where_the_session_is() {
        let session = session(10, 4);
        let late = ChunkRefusal::OutOfOrder { current: 4 };
        assert_eq!(session.next_index(1, 0, 4, at(0)), Err(late));
        assert_eq!(session.next_index(1, 8, 2, at(0)), Err(late));
        let done = ChunkRefusal::OutOfOrder { current: 10 };
        assert_eq!(session.next_index(3, 10, 4, at(0)), Err(done));
    }

    #[test]
    fn a_chunk_of_the_wrong_size_is_told_the_size_it_needs() {
        let session = session(10, 4);
        let four = ChunkRefusal::WrongLength { expected: 4 };
        assert_eq!(session.next_index(0, 0, 3, at(0)), Err(four));
        assert_eq!(session.next_index(0, 0, 5, at(0)), Err(four));
        let two = ChunkRefusal::WrongLength { expected: 2 };
        assert_eq!(session.next_index(2, 8, 4, at(0)), Err(two));
    }

    #[test]
    fn an_expired_session_takes_nothing() {
        let session = session(10, 4);
        assert!(!session.expired(at(99)));
        assert!(session.expired(at(100)));
        assert_eq!(
            session.next_index(0, 0, 4, at(100)),
            Err(ChunkRefusal::Expired)
        );
    }
}
