//! Folders and files for the owner of the account only. On Unix a folder gets 0700 and a
//! file 0600; on Windows both take the rights of the folder above, which are the user's own.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;

/// The files the bridge writes, below its folder.
#[cfg(unix)]
const OWN_FILES: [&str; 9] = [
    "config.json",
    "config.json.tmp",
    "state.json",
    "state.json.tmp",
    "agent-key.p8",
    "logs/bridge.log",
    "logs/bridge.log.1",
    "logs/voice-adapter.log",
    "logs/voice-adapter.log.1",
];

/// Makes `folder`, and those above it that are missing. A folder that is there already
/// keeps its rights: it may have other uses.
pub(crate) fn make_folder(folder: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

/// How to open a file: one that is made is for the user alone.
pub(crate) fn file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.write(true);
    options
}

/// Takes the rights of other accounts away from the bridge's own files in `folder`, not
/// from what a link leads to. The folder and its `logs` are closed too when they are in
/// `home`, where only the bridge and a control client make folders. Any other folder may have other
/// uses: it stays, and an error says that it is open. It goes on after an error and returns
/// the first one.
#[cfg(unix)]
pub(crate) fn close(folder: &Path, home: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for path in OWN_FILES.map(|name| folder.join(name)) {
        if std::fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
            result = result.and(narrow(&path));
        }
    }
    let is_own = is_inside(folder, home);
    for path in [folder.to_owned(), folder.join("logs")] {
        if is_own {
            result = result.and(narrow(&path));
        } else if is_open(&path) {
            result = result.and(Err(io::Error::other("other accounts can open the folder")));
        }
    }
    result
}

#[cfg(not(unix))]
pub(crate) fn close(_folder: &Path, _home: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn is_inside(folder: &Path, home: &Path) -> bool {
    let goes_up = folder
        .components()
        .any(|part| part == std::path::Component::ParentDir);
    home.is_absolute() && !goes_up && folder != home && folder.starts_with(home)
}

#[cfg(unix)]
fn is_open(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path).is_ok_and(|found| found.permissions().mode() & 0o077 != 0)
}

/// Takes the rights of other accounts away from `path`; every other bit stays.
#[cfg(unix)]
fn narrow(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = match std::fs::metadata(path) {
        Ok(found) => found.permissions().mode(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if mode & 0o077 == 0 {
        return Ok(());
    }
    let closed = std::fs::Permissions::from_mode(mode & 0o7700);
    std::fs::set_permissions(path, closed)
}

#[cfg(all(test, unix))]
mod tests;
