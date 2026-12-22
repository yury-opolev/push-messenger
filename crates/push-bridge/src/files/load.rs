//! The file a backend's `send_file` names: inside the allowed roots (symlinks and `..`
//! resolved), a regular file with something in it, checked by its open handle and again by
//! its path, as [`crate::images::load`] does for images. The bytes are not read here: the
//! SDK reads them from the path when it uploads.
//!
//! The messages never name the file's real path.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use push_sdk::{FileSource, OutgoingFile};

use crate::folders::{self, FolderError};
use crate::images::{open, still_at};

/// Why a file was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileError {
    NotFound,
    OutsideRoots,
    NotAFile,
    Empty,
    TooLarge,
    Unreadable,
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "no such file",
            Self::OutsideRoots => "the file is outside the allowed roots",
            Self::NotAFile => "not a regular file",
            Self::Empty => "the file is empty",
            Self::TooLarge => "the file is larger than the server takes",
            Self::Unreadable => "the file cannot be read",
        })
    }
}

impl std::error::Error for FileError {}

/// Where a file is staged and how large it may be.
#[derive(Debug, Clone, Copy)]
pub struct Staging<'a> {
    /// The bridge's own folder for copies, outside the roots.
    pub folder: &'a Path,
    pub max_bytes: u64,
}

/// The file `requested` (relative to `current`) to send, named by its own name. It is
/// copied from the handle that was checked into `staging`, and that copy is what is queued:
/// the SDK opens a path again when it uploads, perhaps much later, and by then the path may
/// lead elsewhere (a link, a FIFO). The caller deletes the copy once the upload is over.
pub fn load(
    requested: &str,
    current: &Path,
    roots: &[PathBuf],
    staging: Staging<'_>,
) -> Result<OutgoingFile, FileError> {
    let resolve = || {
        folders::real_inside(requested, current, roots).map_err(|error| match error {
            FolderError::OutsideRoots => FileError::OutsideRoots,
            _ => FileError::NotFound,
        })
    };
    let real = resolve()?;
    let file = open(&real).map_err(|_| match std::fs::metadata(&real) {
        Ok(metadata) if !metadata.is_file() => FileError::NotAFile,
        Ok(_) => FileError::Unreadable,
        Err(_) => FileError::NotFound,
    })?;
    let metadata = file.metadata().map_err(|_| FileError::Unreadable)?;
    if !metadata.is_file() {
        return Err(FileError::NotAFile);
    }
    if metadata.len() == 0 {
        return Err(FileError::Empty);
    }
    if resolve()? != real || !still_at(&real, &file) {
        return Err(FileError::Unreadable);
    }
    let name = real
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let staged = stage(file, staging)?;
    Ok(OutgoingFile {
        name: name.ok_or(FileError::NotAFile)?,
        source: FileSource::Path(staged),
    })
}

/// Copies the checked `file` into a new file of `staging`, at most `max_bytes`; its path.
fn stage(file: std::fs::File, staging: Staging<'_>) -> Result<PathBuf, FileError> {
    std::fs::create_dir_all(staging.folder).map_err(|_| FileError::Unreadable)?;
    let path = staging.folder.join(uuid::Uuid::new_v4().to_string());
    let copied = copy_limited(file, &path, staging.max_bytes);
    if copied.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    copied.map(|()| path)
}

fn copy_limited(file: std::fs::File, path: &Path, max_bytes: u64) -> Result<(), FileError> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| FileError::Unreadable)?;
    let mut limited = file.take(max_bytes.saturating_add(1));
    let copied = std::io::copy(&mut limited, &mut out).map_err(|_| FileError::Unreadable)?;
    match copied {
        0 => Err(FileError::Empty),
        size if size > max_bytes => Err(FileError::TooLarge),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    struct Fixture {
        dir: TestDir,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = TestDir::new();
        let root = dir.mkdir("root");
        std::fs::write(root.join("report.pdf"), b"%PDF-1.7").unwrap();
        std::fs::write(root.join("empty.txt"), b"").unwrap();
        std::fs::write(dir.path().join("outside.txt"), b"secret").unwrap();
        Fixture { dir, root }
    }

    fn staging(f: &Fixture) -> PathBuf {
        f.dir.path().join("staging")
    }

    fn load_with(f: &Fixture, requested: &str, max_bytes: u64) -> Result<OutgoingFile, FileError> {
        let folder = staging(f);
        let staging = Staging {
            folder: &folder,
            max_bytes,
        };
        load(requested, &f.root, std::slice::from_ref(&f.root), staging)
    }

    fn load_in(f: &Fixture, requested: &str) -> Result<OutgoingFile, FileError> {
        load_with(f, requested, 1_000_000)
    }

    #[test]
    fn a_file_inside_the_roots_is_named_by_its_own_name() {
        let f = fixture();
        let file = load_in(&f, "report.pdf").unwrap();
        assert_eq!(file.name, "report.pdf");
        let FileSource::Path(path) = file.source else {
            panic!("a path");
        };
        assert!(
            path.starts_with(staging(&f)),
            "the copy is outside the roots"
        );
        assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.7");
    }

    #[test]
    fn a_path_outside_the_roots_is_refused_whatever_it_is_called() {
        let f = fixture();
        for path in [
            "../outside.txt",
            "sub/../../outside.txt",
            "missing/../../outside.txt",
        ] {
            assert_eq!(load_in(&f, path), Err(FileError::OutsideRoots), "{path}");
        }
        let absolute = f.dir.path().join("outside.txt");
        assert_eq!(
            load_in(&f, absolute.to_str().unwrap()),
            Err(FileError::OutsideRoots)
        );
    }

    #[test]
    fn what_is_missing_empty_or_no_file_is_refused() {
        let f = fixture();
        assert_eq!(load_in(&f, "nope.bin"), Err(FileError::NotFound));
        assert_eq!(load_in(&f, "empty.txt"), Err(FileError::Empty));
        f.dir.mkdir("root/folder");
        assert!(load_in(&f, "folder").is_err());
    }

    #[test]
    fn the_queued_copy_keeps_the_checked_bytes_whatever_happens_to_the_file_later() {
        let f = fixture();
        let FileSource::Path(copy) = load_in(&f, "report.pdf").unwrap().source else {
            panic!("a path");
        };
        std::fs::write(f.root.join("report.pdf"), b"swapped").unwrap();
        std::fs::remove_file(f.root.join("report.pdf")).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"%PDF-1.7");
    }

    #[test]
    fn a_file_over_the_limit_leaves_no_copy() {
        let f = fixture();
        assert_eq!(load_with(&f, "report.pdf", 7), Err(FileError::TooLarge));
        assert!(load_with(&f, "report.pdf", 8).is_ok());
        let left = std::fs::read_dir(staging(&f)).unwrap().count();
        assert_eq!(left, 1, "only the file that fitted");
    }

    #[test]
    fn every_refusal_has_words_and_none_names_a_path() {
        for error in [
            FileError::NotFound,
            FileError::OutsideRoots,
            FileError::NotAFile,
            FileError::Empty,
            FileError::TooLarge,
            FileError::Unreadable,
        ] {
            assert!(error.to_string().starts_with(char::is_alphabetic));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_roots_is_refused() {
        let f = fixture();
        std::os::unix::fs::symlink(
            f.dir.path().join("outside.txt"),
            f.root.join("innocent.txt"),
        )
        .unwrap();
        assert_eq!(load_in(&f, "innocent.txt"), Err(FileError::OutsideRoots));
    }
}
