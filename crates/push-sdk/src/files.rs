//! Files (docs/attachments.md): what an app sends, what the server lets it send and what a
//! message carries beside images.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use push_domain::MAX_FILES_PER_MESSAGE;
use push_proto::v1;

use crate::SdkError;
use crate::file_name::sanitize_file_name;
use crate::model::Redacted;

/// The largest file a server can be configured to take; the limit while the connection's
/// own is unknown.
pub const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024;

/// What an attachment is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AttachmentKind {
    #[default]
    Image,
    File,
}

impl AttachmentKind {
    pub(crate) fn from_wire(kind: v1::AttachmentKind) -> Self {
        match kind {
            v1::AttachmentKind::File => Self::File,
            v1::AttachmentKind::Image | v1::AttachmentKind::Unspecified => Self::Image,
        }
    }

    pub(crate) fn code(self) -> i64 {
        i64::from(self == Self::File)
    }

    pub(crate) fn from_code(code: i64) -> Self {
        if code == 1 { Self::File } else { Self::Image }
    }
}

/// Where a file stands in the server's scan. Without a scanner it is always `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScanState {
    #[default]
    None,
    /// Not downloadable until the scan ends.
    Pending,
    Clean,
    /// Blocked: its bytes are never served.
    Quarantined,
}

impl ScanState {
    pub(crate) fn from_wire(state: v1::ScanState) -> Self {
        match state {
            v1::ScanState::Unspecified => Self::None,
            v1::ScanState::Pending => Self::Pending,
            v1::ScanState::Clean => Self::Clean,
            v1::ScanState::Quarantined => Self::Quarantined,
        }
    }

    pub(crate) fn code(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Pending => 1,
            Self::Clean => 2,
            Self::Quarantined => 3,
        }
    }

    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Pending,
            2 => Self::Clean,
            3 => Self::Quarantined,
            _ => Self::None,
        }
    }
}

/// Where a file's bytes are.
#[derive(Clone, PartialEq, Eq)]
pub enum FileSource {
    /// Read from disk when it is uploaded, so a large file is never held in memory or in
    /// the outbox.
    Path(PathBuf),
    Bytes(Vec<u8>),
}

impl std::fmt::Debug for FileSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(_) => formatter.write_str("Path(..)"),
            Self::Bytes(bytes) => write!(formatter, "Bytes({:?})", Redacted(bytes.len())),
        }
    }
}

/// A file to send. The server detects the type from the bytes; the name is display
/// metadata, cleaned before it is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct OutgoingFile {
    pub name: String,
    pub source: FileSource,
}

impl std::fmt::Debug for OutgoingFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OutgoingFile")
            .field("name", &Redacted(self.name.len()))
            .field("source", &self.source)
            .finish()
    }
}

/// A queued file: its cleaned name and where its bytes are, with the size it had when it
/// was queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueuedFile {
    pub name: String,
    pub source: FileSource,
    pub size: u64,
    /// The resumable upload session kept for it: its id and chunk size.
    pub session: Option<(String, u64)>,
}

/// Refuses what the server would: no file or too many, an empty one or one over `max_bytes`,
/// a path that is not a file. Returns what to queue; paths are made absolute.
pub(crate) fn check_files(
    files: Vec<OutgoingFile>,
    max_bytes: u64,
) -> Result<Vec<QueuedFile>, SdkError> {
    if files.is_empty() || files.len() > MAX_FILES_PER_MESSAGE {
        return Err(SdkError::Invalid(format!(
            "a message carries 1 to {MAX_FILES_PER_MESSAGE} files"
        )));
    }
    files
        .into_iter()
        .map(|file| check_file(file, max_bytes))
        .collect()
}

fn check_file(file: OutgoingFile, max_bytes: u64) -> Result<QueuedFile, SdkError> {
    if file.name.trim().is_empty() {
        return Err(SdkError::Invalid("a file needs a name".to_owned()));
    }
    let (source, size) = match file.source {
        FileSource::Bytes(bytes) => {
            let size = bytes.len() as u64;
            (FileSource::Bytes(bytes), size)
        }
        FileSource::Path(path) => {
            let metadata = std::fs::metadata(&path)
                .ok()
                .filter(std::fs::Metadata::is_file)
                .ok_or_else(|| {
                    SdkError::Invalid("a file path is not a readable file".to_owned())
                })?;
            let absolute = std::path::absolute(&path)
                .map_err(|error| SdkError::Invalid(format!("a file path: {error}")))?;
            (FileSource::Path(absolute), metadata.len())
        }
    };
    if size == 0 || size > max_bytes {
        return Err(SdkError::Invalid(format!(
            "a file has 1 to {max_bytes} bytes"
        )));
    }
    Ok(QueuedFile {
        name: sanitize_file_name(&file.name),
        source,
        size,
        session: None,
    })
}

/// What the current connection says about files: the largest one and the storage left.
/// Zero is unknown (older servers, or no file capability offered); the quota is `NONE`
/// when the server sets none.
pub(crate) struct FileLimits {
    max_bytes: AtomicU64,
    quota_remaining: AtomicU64,
}

const NO_QUOTA: u64 = u64::MAX;

impl FileLimits {
    pub fn new() -> Self {
        Self {
            max_bytes: AtomicU64::new(0),
            quota_remaining: AtomicU64::new(NO_QUOTA),
        }
    }

    /// Keeps what `Ready` says when the server offers files; forgets it otherwise.
    pub fn take(&self, ready: &v1::Ready, offered: bool) {
        let max = if offered {
            ready.attachment_max_file_bytes
        } else {
            0
        };
        let quota = ready
            .attachment_quota_remaining
            .filter(|_| offered)
            .unwrap_or(NO_QUOTA);
        self.max_bytes.store(max, Ordering::SeqCst);
        self.quota_remaining.store(quota, Ordering::SeqCst);
    }

    pub fn clear(&self) {
        self.max_bytes.store(0, Ordering::SeqCst);
        self.quota_remaining.store(NO_QUOTA, Ordering::SeqCst);
    }

    pub fn max_bytes(&self) -> Option<u64> {
        Some(self.max_bytes.load(Ordering::SeqCst)).filter(|max| *max != 0)
    }

    pub fn quota_remaining(&self) -> Option<u64> {
        Some(self.quota_remaining.load(Ordering::SeqCst)).filter(|left| *left != NO_QUOTA)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(name: &str, size: usize) -> OutgoingFile {
        OutgoingFile {
            name: name.to_owned(),
            source: FileSource::Bytes(vec![1; size]),
        }
    }

    #[test]
    fn files_are_checked_before_anything_is_queued() {
        assert!(check_files(Vec::new(), 100).is_err());
        let many = (0..=MAX_FILES_PER_MESSAGE).map(|_| bytes("a", 1)).collect();
        assert!(check_files(many, 100).is_err());
        assert!(check_files(vec![bytes(" ", 1)], 100).is_err());
        assert!(check_files(vec![bytes("a", 0)], 100).is_err());
        assert!(check_files(vec![bytes("a", 101)], 100).is_err());
        let missing = OutgoingFile {
            name: "a".to_owned(),
            source: FileSource::Path(PathBuf::from("no/such/file")),
        };
        assert!(check_files(vec![missing], 100).is_err());
        let folder = OutgoingFile {
            name: "a".to_owned(),
            source: FileSource::Path(std::env::temp_dir()),
        };
        assert!(check_files(vec![folder], u64::MAX).is_err());

        let queued = check_files(vec![bytes("../x/report.pdf", 100)], 100).unwrap();
        assert_eq!(
            (queued[0].name.as_str(), queued[0].size),
            ("report.pdf", 100)
        );
    }

    #[test]
    fn a_path_is_queued_absolute_with_its_size() {
        let path = std::env::temp_dir().join(format!("push-sdk-{}.bin", uuid::Uuid::now_v7()));
        std::fs::write(&path, [7; 12]).unwrap();
        let file = OutgoingFile {
            name: "twelve.bin".to_owned(),
            source: FileSource::Path(path.clone()),
        };
        let queued = check_files(vec![file], 100).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(queued[0].size, 12);
        assert_eq!(queued[0].source, FileSource::Path(path));
    }

    #[test]
    fn limits_are_known_only_while_files_are_offered() {
        let limits = FileLimits::new();
        assert_eq!((limits.max_bytes(), limits.quota_remaining()), (None, None));
        let ready = v1::Ready {
            attachment_max_file_bytes: 5_000,
            attachment_quota_remaining: Some(0),
            ..Default::default()
        };
        limits.take(&ready, true);
        assert_eq!(limits.max_bytes(), Some(5_000));
        assert_eq!(
            limits.quota_remaining(),
            Some(0),
            "zero left is not unlimited"
        );
        limits.take(&v1::Ready::default(), true);
        assert_eq!(limits.quota_remaining(), None, "unset is unlimited");
        limits.take(&ready, false);
        assert_eq!((limits.max_bytes(), limits.quota_remaining()), (None, None));
        limits.take(&ready, true);
        limits.clear();
        assert_eq!((limits.max_bytes(), limits.quota_remaining()), (None, None));
    }

    #[test]
    fn kinds_and_scan_states_survive_their_storage_codes() {
        for kind in [AttachmentKind::Image, AttachmentKind::File] {
            assert_eq!(AttachmentKind::from_code(kind.code()), kind);
        }
        for state in [
            ScanState::None,
            ScanState::Pending,
            ScanState::Clean,
            ScanState::Quarantined,
        ] {
            assert_eq!(ScanState::from_code(state.code()), state);
        }
    }
}
