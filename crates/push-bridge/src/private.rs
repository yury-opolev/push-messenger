//! Folders and files for the owner of the account only. On Unix a folder gets 0700 and a
//! file 0600; on Windows both take the rights of the folder above, which are the user's own.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;

/// Makes `folder`, and those above it that are missing. A folder that is there already is
/// closed to other accounts if this account may do so.
pub(crate) fn make_folder(folder: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)?;
    let _ = narrow(folder);
    Ok(())
}

/// How to open a file: one that is made is for the user alone.
pub(crate) fn file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.write(true);
    options
}

/// Takes the rights of other accounts away from `folder` and from the files in it, not from
/// what a link leads to and not from the folders in it. It goes on after an error and
/// returns the first one.
pub(crate) fn close_folder(folder: &Path) -> io::Result<()> {
    let mut result = narrow(folder);
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            result = result.and(narrow(&entry.path()));
        }
    }
    result
}

/// Takes the rights of other accounts away from `path`; the user's own rights stay.
#[cfg(unix)]
fn narrow(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = std::fs::metadata(path)?.permissions().mode();
    if mode & 0o077 == 0 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o700))
}

#[cfg(not(unix))]
fn narrow(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests;
