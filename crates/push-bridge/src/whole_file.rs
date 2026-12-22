//! Files that are written whole or not at all.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::private;

/// Writes `<path>.tmp`, then renames it over `path`: a crash leaves the old file or the
/// new one, never half of one. Makes the folder when it is missing. Both are for the user
/// alone (see [`private`]).
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        private::make_folder(parent)?;
    }
    let mut temporary = path.to_owned().into_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    // The rest of a run that was stopped, or a link: neither is written through.
    let _ = std::fs::remove_file(&temporary);
    let opened = private::file_options().create_new(true).open(&temporary);
    let written = opened.and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    written
        .and_then(|()| std::fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn a_file_is_made_with_its_folder_and_then_replaced() {
        let dir = TestDir::new();
        let path = dir.path().join("new").join("file.json");
        write(&path, b"one").unwrap();
        write(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = TestDir::new();
        // A folder cannot be replaced by a file.
        let path = dir.mkdir("taken");
        assert!(write(&path, b"one").is_err());
        assert!(path.is_dir());
        assert!(!dir.path().join("taken.tmp").exists());
    }
}
