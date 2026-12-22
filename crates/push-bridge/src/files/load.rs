//! The file a backend's `send_file` names: inside the allowed roots (symlinks and `..`
//! resolved), a regular file with something in it, checked by its open handle and again by
//! its path, as [`crate::images::load`] does for images. The bytes are not read here: the
//! SDK reads them from the path when it uploads.
//!
//! The messages never name the file's real path.

use std::fmt;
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
    Unreadable,
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "no such file",
            Self::OutsideRoots => "the file is outside the allowed roots",
            Self::NotAFile => "not a regular file",
            Self::Empty => "the file is empty",
            Self::Unreadable => "the file cannot be read",
        })
    }
}

impl std::error::Error for FileError {}

/// The file `requested` (relative to `current`) to send, named by its own name.
pub fn load(requested: &str, current: &Path, roots: &[PathBuf]) -> Result<OutgoingFile, FileError> {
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
    Ok(OutgoingFile {
        name: name.ok_or(FileError::NotAFile)?,
        source: FileSource::Path(real),
    })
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

    fn load_in(f: &Fixture, requested: &str) -> Result<OutgoingFile, FileError> {
        load(requested, &f.root, std::slice::from_ref(&f.root))
    }

    #[test]
    fn a_file_inside_the_roots_is_named_by_its_own_name() {
        let f = fixture();
        let file = load_in(&f, "report.pdf").unwrap();
        assert_eq!(file.name, "report.pdf");
        assert!(matches!(file.source, FileSource::Path(path) if path.ends_with("report.pdf")));
    }

    #[test]
    fn a_path_outside_the_roots_is_refused_whatever_it_is_called() {
        let f = fixture();
        for path in ["../outside.txt", "sub/../../outside.txt"] {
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
    fn every_refusal_has_words_and_none_names_a_path() {
        for error in [
            FileError::NotFound,
            FileError::OutsideRoots,
            FileError::NotAFile,
            FileError::Empty,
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
