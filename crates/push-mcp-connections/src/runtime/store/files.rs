use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[cfg(unix)]
#[path = "files_unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "files_windows.rs"]
mod platform;

pub(super) fn root() -> Result<PathBuf, String> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("credential profile directory unavailable")?;
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or("credential profile directory unavailable")?;
    #[cfg(target_os = "macos")]
    let base = home.join("Library").join("Application Support");
    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    if !base.is_absolute()
        || !base.starts_with(&home)
        || base
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("credential directory must be inside the user profile".into());
    }
    Ok(base.join("push-messenger").join("credentials"))
}

pub(super) fn prepare(root: &Path) -> Result<(), String> {
    if !root.is_absolute() {
        return Err("credential directory must be absolute".into());
    }
    let mut missing = Vec::new();
    for ancestor in root.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if !meta.is_dir() || platform::is_link(&meta) {
                    return Err("unsafe encrypted credential directory".into());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(ancestor),
            Err(error) => {
                return Err(io_error(
                    "encrypted credential directory unavailable",
                    error,
                ));
            }
        }
    }
    for dir in missing.into_iter().rev() {
        platform::create_dir(dir)
            .map_err(|error| io_error("cannot create private credential directory", error))?;
    }
    platform::validate(root, true)
        .map_err(|error| io_error("unsafe encrypted credential directory", error))
}

pub(super) fn validate_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || platform::is_link(&meta) {
                return Err("unsafe encrypted credential file".into());
            }
            platform::validate(path, false)
                .map_err(|error| io_error("unsafe encrypted credential file", error))?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(
            "encrypted credential file unreadable; sign in again",
            error,
        )),
    }
}

pub(super) fn read(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    read_bounded(path, super::envelope::MAX_FILE)
}

pub(super) fn read_bounded(
    path: &Path,
    limit: usize,
) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    if !validate_file(path)? {
        return Ok(None);
    }
    let file = platform::open_read(path)
        .map_err(|error| io_error("encrypted credential file unreadable; sign in again", error))?;
    let meta = file
        .metadata()
        .map_err(|error| io_error("encrypted credential file unreadable; sign in again", error))?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err("invalid encrypted credential; sign in again".into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error("encrypted credential file unreadable; sign in again", error))?;
    if bytes.len() > limit {
        return Err("invalid encrypted credential; sign in again".into());
    }
    Ok(Some(bytes))
}

/// How a replacement or a removal is tried.
type Attempts = fn(&mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()>;

fn once(attempt: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    attempt()
}

/// Writes a credential file. It waits a short time for a file that something else holds,
/// so it belongs on a thread that may block.
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, platform::while_held)
}

/// [`write`] with one try, for the diagnostics: they write where a line is logged.
pub(super) fn write_once(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, once)
}

fn write_with(path: &Path, bytes: &[u8], attempts: Attempts) -> Result<(), String> {
    validate_file(path)?;
    let temp = path.with_extension(format!("{}.tmp", oauth2::CsrfToken::new_random().secret()));
    let result = (|| {
        let mut file = platform::create_file(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        platform::validate(&temp, false)?;
        attempts(&mut || platform::replace(&temp, path))?;
        platform::sync_parent(path)
    })();
    let cleanup = match attempts(&mut || fs::remove_file(&temp)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    result
        .and(cleanup)
        .map_err(|error| io_error("encrypted credential file write failed", error))
}

/// Removes a credential file, waiting as [`write`] does.
pub(super) fn remove(path: &Path) -> Result<(), String> {
    remove_with(path, platform::while_held)
}

/// [`remove`] with one try, for the diagnostics.
pub(super) fn remove_once(path: &Path) -> Result<(), String> {
    remove_with(path, once)
}

fn remove_with(path: &Path, attempts: Attempts) -> Result<(), String> {
    // unlink removes a link itself, never its target.
    match attempts(&mut || fs::remove_file(path)) {
        Ok(()) => platform::sync_parent(path)
            .map_err(|error| io_error("encrypted credential file deletion failed", error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error("encrypted credential file deletion failed", error)),
    }
}

fn io_error(message: &'static str, error: std::io::Error) -> String {
    match error
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
    {
        Some(code) => format!("{message} (OS error {code})"),
        None => message.to_owned(),
    }
}

pub(super) fn cleanup_temporary(root: &Path, owned: fn(&str) -> bool) -> Result<(), String> {
    prepare(root)?;
    let entries = fs::read_dir(root)
        .map_err(|error| io_error("encrypted credential directory unavailable", error))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| io_error("encrypted credential directory unavailable", error))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if owned(name) && validate_file(&entry.path())? {
            remove_once(&entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod diagnostic_tests;
#[cfg(all(test, windows))]
mod held_tests;
