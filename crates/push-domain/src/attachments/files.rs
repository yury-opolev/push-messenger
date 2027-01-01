//! File attachments (docs/attachments.md): the kind and scan state of an upload, the
//! storage quota, and the store that keeps them.
//!
//! The storage quota counts the bytes of every live attachment of a user. Deleting a
//! message, deleting the user or collecting an unclaimed upload deletes the rows, so those
//! bytes are released without any bookkeeping of their own.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::{Attachment, BlobRecord, Quota};
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, UploadSessionId, UserId};

/// Which storage limit an upload hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageLimit {
    /// The bytes of all live attachments of the user.
    Total,
    /// The file bytes received in a rolling 24 hours.
    FileDay,
}

/// What an attachment holds. The codes are stored, so they never change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AttachmentKind {
    /// A re-encoded image with a thumbnail. Rows stored before files existed are images.
    #[default]
    Image,
    /// Any other file, stored as it was uploaded.
    File,
}

impl AttachmentKind {
    /// The stored code.
    pub fn code(self) -> i16 {
        match self {
            Self::Image => 1,
            Self::File => 2,
        }
    }
}

impl TryFrom<i16> for AttachmentKind {
    type Error = DomainError;

    /// The kind of a stored code.
    fn try_from(code: i16) -> Result<Self, DomainError> {
        match code {
            1 => Ok(Self::Image),
            2 => Ok(Self::File),
            _ => Err(DomainError::Store(format!(
                "unknown attachment kind {code}"
            ))),
        }
    }
}

/// Where a file is in the server's content scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScanState {
    /// Not scanned: scanning is off, or the attachment is an image.
    #[default]
    None,
    /// Waiting for a verdict. The file cannot be downloaded yet.
    Pending,
    Clean,
    /// Found unsafe. The file cannot be downloaded.
    Quarantined,
}

impl ScanState {
    /// The stored code.
    pub fn code(self) -> i16 {
        match self {
            Self::None => 0,
            Self::Pending => 1,
            Self::Clean => 2,
            Self::Quarantined => 3,
        }
    }

    /// Whether a file in `self` may move to `to`. A verdict moves a pending file only.
    pub fn may_become(self, to: Self) -> bool {
        self == Self::Pending && matches!(to, Self::Clean | Self::Quarantined)
    }

    /// Whether the bytes may be handed out.
    pub fn downloadable(self) -> bool {
        matches!(self, Self::None | Self::Clean)
    }
}

impl TryFrom<i16> for ScanState {
    type Error = DomainError;

    /// The state of a stored code.
    fn try_from(code: i16) -> Result<Self, DomainError> {
        match code {
            0 => Ok(Self::None),
            1 => Ok(Self::Pending),
            2 => Ok(Self::Clean),
            3 => Ok(Self::Quarantined),
            _ => Err(DomainError::Store(format!("unknown scan state {code}"))),
        }
    }
}

/// The file side of an attachment row. The rest of the row is [`Attachment`](super::Attachment).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileMeta {
    pub kind: AttachmentKind,
    /// The cleaned name the sender gave. Empty for images.
    pub file_name: String,
    pub scan_state: ScanState,
    /// SHA-256 of the bytes as uploaded, before any re-encoding.
    pub upload_sha256: Option<Vec<u8>>,
}

/// The storage limits. A limit of 0 means unlimited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageQuota {
    /// Bytes of live attachments one user may hold.
    pub bytes_per_user: u64,
    /// File bytes one user may receive in a rolling 24 hours.
    pub file_bytes_per_day: u64,
}

/// An upload to store: its row, its bytes' reference, its file side and the limits it must pass
/// together with the insert.
#[derive(Debug, Clone)]
pub struct FileUpload {
    pub attachment: Attachment,
    pub blob: BlobRecord,
    pub meta: FileMeta,
    pub storage: StorageQuota,
    /// The largest file allowed, which the daily file bytes never go below.
    pub max_file_bytes: u64,
    /// The upload session this file completes, if any. [`AttachmentFileStore::put_file`]
    /// closes it in the same transaction, before the limits are checked, so its declared
    /// size no longer counts against them. Its opening and its chunks are in the upload log
    /// already, so the file adds nothing to it. A session that is gone or another user's is
    /// refused as `TargetNotFound`.
    pub session: Option<UploadSessionId>,
}

impl FileUpload {
    /// An image with the default file side, under no storage limit.
    pub fn image(attachment: Attachment, blob: BlobRecord) -> Self {
        Self {
            attachment,
            blob,
            meta: FileMeta::default(),
            storage: StorageQuota::default(),
            max_file_bytes: 0,
            session: None,
        }
    }

    /// Checks the storage limits, given the bytes the user holds and has received as files
    /// in the last 24 hours. The stores call it under the uploader's lock.
    pub fn check_limits(&self, used: u64, file_day_bytes: u64) -> DomainResult<()> {
        let size = self.attachment.size;
        self.storage
            .check_storage(used, size)
            .map_err(|remaining| DomainError::StorageExceeded {
                limit: StorageLimit::Total,
                remaining,
            })?;
        // The bytes of a session counted when its chunks came.
        if self.meta.kind != AttachmentKind::File || self.session.is_some() {
            return Ok(());
        }
        self.storage
            .check_file_day(file_day_bytes, size, self.max_file_bytes)
    }
}

/// Whether `incoming` more bytes fit a storage `limit` when `used` are held. If not,
/// the bytes that still fit.
pub fn check_storage(used: u64, limit: u64, incoming: u64) -> Result<(), u64> {
    if limit == 0 || used.saturating_add(incoming) <= limit {
        return Ok(());
    }
    Err(limit.saturating_sub(used))
}

/// Whether a file of `incoming` bytes fits the daily file bytes when `received` came in the
/// last 24 hours. A limit under `max_file_bytes` is raised to it, so one file of the largest
/// allowed size is never refused only because the limit is small. If it does not fit, the
/// bytes that still fit.
pub fn check_file_day_bytes(
    received: u64,
    limit: u64,
    incoming: u64,
    max_file_bytes: u64,
) -> Result<(), u64> {
    if limit == 0 {
        return Ok(());
    }
    check_storage(received, limit.max(max_file_bytes), incoming)
}

impl StorageQuota {
    /// [`check_storage`] against `bytes_per_user`.
    pub fn check_storage(&self, used: u64, incoming: u64) -> Result<(), u64> {
        check_storage(used, self.bytes_per_user, incoming)
    }

    /// [`Self::check_file_day_bytes`], as the refusal of an upload.
    pub fn check_file_day(
        &self,
        received: u64,
        incoming: u64,
        max_file_bytes: u64,
    ) -> DomainResult<()> {
        self.check_file_day_bytes(received, incoming, max_file_bytes)
            .map_err(|remaining| DomainError::StorageExceeded {
                limit: StorageLimit::FileDay,
                remaining,
            })
    }

    /// [`check_file_day_bytes`] against `file_bytes_per_day`.
    pub fn check_file_day_bytes(
        &self,
        received: u64,
        incoming: u64,
        max_file_bytes: u64,
    ) -> Result<(), u64> {
        check_file_day_bytes(received, self.file_bytes_per_day, incoming, max_file_bytes)
    }
}

/// The scan verdict inside a transaction, so it commits with what the verdict causes: the entry
/// that is published again and the record of the trail. Every [`Tx`](crate::Tx) is one.
#[async_trait]
pub trait ScanTx: Send {
    /// Like [`AttachmentFileStore::set_scan_state`], in this transaction: nothing is decided
    /// until it commits, and a rollback leaves the file pending, so the verdict can be given again.
    /// Gives the row as it is after the verdict, read under the lock the change takes, so it
    /// shows a send that claimed the file just before. `None` when nothing moved.
    async fn set_scan_state(
        &mut self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<Option<Attachment>>;
}

/// File metadata and storage accounting. Every [`Store`](crate::Store) is one.
#[async_trait]
pub trait AttachmentFileStore: Send + Sync {
    /// Bytes held by the live attachments of `user`, claimed or not.
    async fn storage_used(&self, user: UserId) -> DomainResult<u64>;
    /// The file side of an attachment. `None` when the attachment does not exist.
    async fn file_meta(&self, id: AttachmentId) -> DomainResult<Option<FileMeta>>;
    /// Like [`AttachmentStore::put`], with the file side and the storage limits. One
    /// transaction under the uploader's lock writes the row with its file side and the upload
    /// log, after the limits pass; two uploads cannot both take the last bytes.
    async fn put_file(
        &self,
        upload: FileUpload,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Counts an upload of `user` that brought `bytes` and was not stored, as a stored one.
    async fn note_refused(
        &self,
        user: UserId,
        kind: AttachmentKind,
        bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Moves the scan state from `from` to `to`, at `at`, when it still is `from` and
    /// [`ScanState::may_become`] allows it. `false` otherwise, or when the attachment is gone.
    async fn set_scan_state(
        &self,
        id: AttachmentId,
        from: ScanState,
        to: ScanState,
        at: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// Leases up to `limit` pending files for `lease` from `now`, oldest first, to the
    /// caller. A file whose lease has not run out is not handed out again, so with several
    /// replicas each file is scanned by one at a time.
    async fn claim_pending_scans(
        &self,
        now: DateTime<Utc>,
        lease: TimeDelta,
        limit: u32,
    ) -> DomainResult<Vec<Attachment>>;
    /// Drops the bytes of up to `limit` quarantined files whose verdict came at or before
    /// `scanned_before`, and returns them. The rows stay, so clients keep seeing the file as
    /// blocked; the bytes go through the deletion queue, which waits for an audit copy.
    async fn release_quarantined(
        &self,
        scanned_before: DateTime<Utc>,
        limit: u32,
    ) -> DomainResult<Vec<AttachmentId>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_storage_accepts_anything() {
        assert_eq!(check_storage(u64::MAX, 0, u64::MAX), Ok(()));
    }

    #[test]
    fn storage_accepts_an_exact_fit() {
        assert_eq!(check_storage(40, 100, 60), Ok(()));
    }

    #[test]
    fn storage_refuses_one_byte_over_with_the_remaining_bytes() {
        assert_eq!(check_storage(40, 100, 61), Err(60));
    }

    #[test]
    fn storage_over_the_limit_already_has_nothing_remaining() {
        assert_eq!(check_storage(120, 100, 1), Err(0));
    }

    #[test]
    fn storage_sums_without_overflow() {
        assert_eq!(check_storage(u64::MAX, 100, u64::MAX), Err(0));
    }

    #[test]
    fn a_small_day_limit_still_admits_one_largest_file() {
        assert_eq!(check_file_day_bytes(0, 10, 100, 100), Ok(()));
    }

    #[test]
    fn the_day_limit_refuses_what_is_left_over() {
        assert_eq!(check_file_day_bytes(150, 400, 251, 100), Err(250));
        assert_eq!(check_file_day_bytes(150, 400, 250, 100), Ok(()));
    }

    #[test]
    fn an_unlimited_day_limit_accepts_anything() {
        assert_eq!(check_file_day_bytes(u64::MAX, 0, 1, 100), Ok(()));
    }

    #[test]
    fn the_quota_applies_its_own_limits() {
        let quota = StorageQuota {
            bytes_per_user: 100,
            file_bytes_per_day: 10,
        };
        assert_eq!(quota.check_storage(99, 2), Err(1));
        assert_eq!(quota.check_file_day_bytes(0, 100, 100), Ok(()));
        assert_eq!(quota.check_file_day_bytes(1, 100, 100), Err(99));
        assert_eq!(StorageQuota::default().check_storage(5, u64::MAX), Ok(()));
    }

    #[test]
    fn codes_round_trip_and_unknown_codes_are_refused() {
        for kind in [AttachmentKind::Image, AttachmentKind::File] {
            assert_eq!(AttachmentKind::try_from(kind.code()), Ok(kind));
        }
        for state in [
            ScanState::None,
            ScanState::Pending,
            ScanState::Clean,
            ScanState::Quarantined,
        ] {
            assert_eq!(ScanState::try_from(state.code()), Ok(state));
        }
        assert!(AttachmentKind::try_from(0).is_err());
        assert!(ScanState::try_from(4).is_err());
    }

    #[test]
    fn only_a_pending_file_gets_a_verdict() {
        assert!(ScanState::Pending.may_become(ScanState::Clean));
        assert!(ScanState::Pending.may_become(ScanState::Quarantined));
        assert!(!ScanState::Pending.may_become(ScanState::Pending));
        assert!(!ScanState::Pending.may_become(ScanState::None));
        assert!(!ScanState::Quarantined.may_become(ScanState::Clean));
        assert!(!ScanState::None.may_become(ScanState::Pending));
    }

    #[test]
    fn only_unscanned_and_clean_files_download() {
        assert!(ScanState::None.downloadable());
        assert!(ScanState::Clean.downloadable());
        assert!(!ScanState::Pending.downloadable());
        assert!(!ScanState::Quarantined.downloadable());
        assert_eq!(AttachmentKind::default(), AttachmentKind::Image);
    }
}
