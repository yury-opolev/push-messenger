//! The inbox: the folder the owner's files are saved in, one folder for each day, always
//! inside the agent's roots (symlinks resolved, checked again each time a folder is made),
//! and its size cap: before a file is saved the oldest files go until it fits.
//!
//! The functions block on the file system: call them from a blocking task.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::folders::{self, FolderError};

/// Why the inbox cannot take a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxError {
    /// The inbox, or what a link in it points to, is outside the roots.
    OutsideRoots,
    /// The file is larger than the whole inbox may hold.
    TooLarge,
    /// A folder could not be made or read.
    Unusable,
}

/// The inbox folder and its size cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbox {
    dir: PathBuf,
    max_bytes: u64,
}

/// A file in the inbox.
struct Kept {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
}

/// How deep below the inbox its files are: `<day>/<file>`, with room to spare.
const DEPTH: usize = 3;

impl Inbox {
    pub fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self { dir, max_bytes }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// The folder for `day` (`2026-12-22`), made if need be: its real path, which is
    /// inside one of `roots`. Nothing is made when the inbox itself is outside them.
    pub fn day_dir(&self, day: &str, roots: &[PathBuf]) -> Result<PathBuf, InboxError> {
        let dir = self.dir.join(day);
        resolved_inside(&dir, roots)?;
        std::fs::create_dir_all(&dir).map_err(|_| InboxError::Unusable)?;
        let text = dir.to_str().ok_or(InboxError::Unusable)?;
        folders::real_inside(text, Path::new("."), roots).map_err(|error| match error {
            FolderError::OutsideRoots => InboxError::OutsideRoots,
            _ => InboxError::Unusable,
        })
    }

    /// Deletes the oldest files until `incoming` more bytes fit under the cap, and the day
    /// folders that were emptied; how many files went. A file larger than the cap never
    /// fits. Links are never followed, and nothing outside the inbox is touched.
    pub fn make_room(&self, incoming: u64) -> Result<usize, InboxError> {
        if incoming > self.max_bytes {
            return Err(InboxError::TooLarge);
        }
        let mut kept = Vec::new();
        collect(&self.dir, 0, &mut kept);
        let mut total: u64 = kept.iter().map(|file| file.size).sum();
        kept.sort_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
        let mut removed = 0;
        for file in kept {
            if total.saturating_add(incoming) <= self.max_bytes {
                break;
            }
            if std::fs::remove_file(&file.path).is_ok() {
                total = total.saturating_sub(file.size);
                removed += 1;
                // Only succeeds when the day folder is empty now.
                let _ = file.path.parent().map(std::fs::remove_dir);
            }
        }
        Ok(removed)
    }
}

/// Adds the files below `dir` (not through links) to `kept`.
fn collect(dir: &Path, depth: usize, kept: &mut Vec<Kept>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth + 1 < DEPTH {
            collect(&entry.path(), depth + 1, kept);
        } else if kind.is_file()
            && let Ok(metadata) = entry.metadata()
        {
            kept.push(Kept {
                path: entry.path(),
                modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                size: metadata.len(),
            });
        }
    }
}

/// The real path `path` will have once made, when that is inside one of `roots`: its deepest
/// existing folder with links resolved, then the names still to be made (no `..`).
pub fn resolved_inside(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, InboxError> {
    let mut missing = Vec::new();
    let mut here = path;
    let real = loop {
        if let Ok(real) = std::fs::canonicalize(here) {
            break real;
        }
        match (here.components().next_back(), here.parent()) {
            (Some(Component::Normal(name)), Some(parent)) => {
                missing.push(name.to_owned());
                here = parent;
            }
            _ => return Err(InboxError::Unusable),
        }
    };
    let real = missing
        .iter()
        .rev()
        .fold(real, |path, name| path.join(name));
    let inside = roots
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .any(|root| real.starts_with(root));
    if inside {
        Ok(real)
    } else {
        Err(InboxError::OutsideRoots)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_dir::TestDir;

    struct Fixture {
        dir: TestDir,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = TestDir::new();
        let root = dir.mkdir("root");
        Fixture { dir, root }
    }

    /// Writes `size` bytes at `<inbox>/<day>/<name>`, modified `age` ago.
    fn put(inbox: &Path, day: &str, name: &str, size: usize, age: u64) -> PathBuf {
        let dir = inbox.join(day);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, vec![0_u8; size]).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let at = SystemTime::now() - Duration::from_secs(age);
        file.set_modified(at).unwrap();
        path
    }

    #[test]
    fn the_day_folder_is_made_inside_the_roots() {
        let f = fixture();
        let inbox = Inbox::new(f.root.join(".push-inbox"), 1000);
        let day = inbox
            .day_dir("2026-12-22", std::slice::from_ref(&f.root))
            .unwrap();
        assert!(day.is_dir());
        assert!(day.ends_with(Path::new(".push-inbox").join("2026-12-22")));
        assert_eq!(
            inbox.day_dir("2026-12-22", std::slice::from_ref(&f.root)),
            Ok(day)
        );
    }

    #[test]
    fn an_inbox_outside_the_roots_makes_nothing() {
        let f = fixture();
        let outside = f.dir.path().join("elsewhere").join("inbox");
        let inbox = Inbox::new(outside.clone(), 1000);
        assert_eq!(
            inbox.day_dir("2026-12-22", std::slice::from_ref(&f.root)),
            Err(InboxError::OutsideRoots)
        );
        assert!(!outside.exists());
        let climbing = Inbox::new(f.root.join("..").join("up"), 1000);
        assert_eq!(
            climbing.day_dir("d", std::slice::from_ref(&f.root)),
            Err(InboxError::OutsideRoots)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_roots_is_refused() {
        let f = fixture();
        let elsewhere = f.dir.mkdir("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, f.root.join("inbox")).unwrap();
        let inbox = Inbox::new(f.root.join("inbox"), 1000);
        assert_eq!(
            inbox.day_dir("2026-12-22", std::slice::from_ref(&f.root)),
            Err(InboxError::OutsideRoots)
        );
        assert!(!elsewhere.join("2026-12-22").exists());
    }

    #[test]
    fn the_oldest_files_go_first_until_the_new_one_fits() {
        let f = fixture();
        let dir = f.root.join("in");
        let old = put(&dir, "2026-12-20", "old.bin", 400, 300);
        let middle = put(&dir, "2026-12-21", "middle.bin", 400, 200);
        let new = put(&dir, "2026-12-21", "new.bin", 100, 100);
        let inbox = Inbox::new(dir.clone(), 1000);
        assert_eq!(inbox.make_room(100), Ok(0), "900 bytes fit 100 more");
        assert_eq!(inbox.make_room(300), Ok(1));
        assert!(!old.exists() && middle.exists() && new.exists());
        assert!(!dir.join("2026-12-20").exists(), "the emptied day is gone");
        assert_eq!(inbox.make_room(600), Ok(1));
        assert!(!middle.exists() && new.exists());
        assert_eq!(inbox.make_room(1001), Err(InboxError::TooLarge));
        assert!(new.exists(), "a file that never fits deletes nothing");
    }

    #[test]
    fn nothing_outside_the_inbox_is_touched() {
        let f = fixture();
        let neighbour = put(&f.root, "other", "keep.bin", 900, 900);
        let inbox = Inbox::new(f.root.join("in"), 100);
        assert_eq!(inbox.make_room(100), Ok(0));
        assert!(neighbour.exists());
        assert_eq!(Inbox::new(f.root.join("never-made"), 5).make_room(5), Ok(0));
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed_when_making_room() {
        let f = fixture();
        let elsewhere = f.dir.mkdir("elsewhere");
        let outside = put(&elsewhere, "d", "big.bin", 900, 900);
        let dir = f.root.join("in");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("link")).unwrap();
        let inbox = Inbox::new(dir, 100);
        assert_eq!(inbox.make_room(100), Ok(0));
        assert!(outside.exists());
    }
}
