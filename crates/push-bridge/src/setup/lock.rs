//! One `setup` at a time for each user of this computer. Two at once could take each
//! other's key and configuration for their own.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use super::{SetupProblem, failed};
use crate::config;

/// The user's lock file, next to the folders of the agents and in none of them.
pub fn lock_path() -> PathBuf {
    config::default_dir().with_file_name("setup.lock")
}

/// Holds the lock until the file is dropped.
pub(super) fn take(path: &Path) -> Result<File, SetupProblem> {
    try_take(path)
        .map_err(|_| failed("the lock file could not be locked"))?
        .ok_or(SetupProblem::Busy)
}

/// The lock of `path`, held until the file is dropped; `None` while another process holds
/// it. The system also frees it when the process ends in any other way, so a file that is
/// left over locks nothing.
pub fn try_take(path: &Path) -> std::io::Result<Option<File>> {
    let file = open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    // Other accounts must not be able to hold the lock.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}
