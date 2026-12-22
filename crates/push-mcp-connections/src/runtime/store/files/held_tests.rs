//! Windows: something else (a virus scanner) holds a credential file for a moment.

use super::*;
use std::os::windows::fs::OpenOptionsExt;
use std::thread;
use std::time::{Duration, Instant};

/// Others may read a held file, and neither replace nor remove it.
const SHARE_READ_ONLY: u32 = 1;
const MOMENT: Duration = Duration::from_millis(200);

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(format!(
                ".credential-held-test-{}",
                oauth2::CsrfToken::new_random().secret()
            ));
        prepare(&root).unwrap();
        Self(root)
    }

    /// A credential file that holds `old`.
    fn credential(&self) -> PathBuf {
        let path = self.0.join("credential");
        write(&path, b"old").unwrap();
        path
    }

    fn count(&self) -> usize {
        fs::read_dir(&self.0).unwrap().count()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // A failed test may still hold a file: do not panic a second time.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hold(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_ONLY)
        .open(path)
        .unwrap()
}

/// Holds `path` now and lets it go after a moment.
fn hold_for_a_moment(path: &Path) -> thread::JoinHandle<()> {
    let held = hold(path);
    thread::spawn(move || {
        thread::sleep(MOMENT);
        drop(held);
    })
}

fn assert_waited_to_the_limit(start: Instant) {
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(900), "{waited:?}");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
}

#[test]
fn a_replacement_waits_until_the_old_file_is_let_go() {
    let directory = Directory::new();
    let path = directory.credential();
    let holder = hold_for_a_moment(&path);
    write(&path, b"new").unwrap();
    holder.join().unwrap();
    assert_eq!(read(&path).unwrap().unwrap().as_slice(), b"new");
    assert_eq!(directory.count(), 1);
}

#[test]
fn a_replacement_waits_until_the_new_file_is_let_go() {
    let directory = Directory::new();
    let path = directory.credential();
    let new = directory.0.join("new");
    write(&new, b"new").unwrap();
    let holder = hold_for_a_moment(&new);
    platform::while_held(&mut || platform::replace(&new, &path)).unwrap();
    holder.join().unwrap();
    assert_eq!(read(&path).unwrap().unwrap().as_slice(), b"new");
}

#[test]
fn a_replacement_of_a_file_held_for_ever_ends_and_keeps_the_old_file() {
    let directory = Directory::new();
    let path = directory.credential();
    let held = hold(&path);
    let start = Instant::now();
    let error = write(&path, b"new").unwrap_err();
    assert_waited_to_the_limit(start);
    assert_eq!(error, "encrypted credential file write failed (OS error 5)");
    drop(held);
    assert_eq!(read(&path).unwrap().unwrap().as_slice(), b"old");
    assert_eq!(directory.count(), 1);
}

#[test]
fn a_removal_waits_until_the_file_is_let_go() {
    let directory = Directory::new();
    let path = directory.credential();
    let holder = hold_for_a_moment(&path);
    remove(&path).unwrap();
    holder.join().unwrap();
    assert_eq!(directory.count(), 0);
}

#[test]
fn a_removal_of_a_file_held_for_ever_ends_and_keeps_the_file() {
    let directory = Directory::new();
    let path = directory.credential();
    let held = hold(&path);
    let start = Instant::now();
    let error = remove(&path).unwrap_err();
    assert_waited_to_the_limit(start);
    assert_eq!(
        error,
        "encrypted credential file deletion failed (OS error 32)"
    );
    drop(held);
    assert_eq!(read(&path).unwrap().unwrap().as_slice(), b"old");
}

#[test]
fn another_error_is_not_tried_again() {
    let directory = Directory::new();
    let path = directory.credential();
    let start = Instant::now();
    let missing = directory.0.join("missing");
    let error = platform::while_held(&mut || platform::replace(&missing, &path)).unwrap_err();
    // Well under the limit of one second, also on a busy computer.
    let limit = Duration::from_millis(700);
    assert!(start.elapsed() < limit, "{:?}", start.elapsed());
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(read(&path).unwrap().unwrap().as_slice(), b"old");
}
