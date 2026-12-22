#![allow(unsafe_code)]
use super::*;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub(super) fn create_dir(path: &Path) -> std::io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => validate(path, true),
        result => result,
    }
}

pub(super) fn validate(path: &Path, directory: bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions or side effects.
    if meta.uid() != unsafe { libc::geteuid() }
        || is_link(&meta)
        || meta.mode() & 0o777 != if directory { 0o700 } else { 0o600 }
        || (directory && !meta.is_dir())
        || (!directory && !meta.is_file())
    {
        return Err(std::io::Error::other("credential permissions rejected"));
    }
    Ok(())
}

pub(super) fn open_read(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

pub(super) fn create_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// A file that another program reads can be replaced and removed here: one try.
pub(super) fn while_held(attempt: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    attempt()
}

pub(super) fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

pub(super) fn sync_parent(path: &Path) -> std::io::Result<()> {
    File::open(path.parent().expect("credential parent"))?.sync_all()
}
