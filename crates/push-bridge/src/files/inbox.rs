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
    /// The inbox is a link (a symlink or a junction).
    Linked,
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

impl Inbox {
    fn remove(&self, dir: &Path, file: &Path) -> std::io::Result<()> {
        if is_link(&self.dir) {
            return Err(std::io::Error::other("the inbox is a link"));
        }
        remove(dir, file)
    }

    pub fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self { dir, max_bytes }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// The inbox's real path when it is inside one of `roots` and is not itself a link;
    /// a link could lead anywhere, and everything below it would follow.
    fn checked(&self, roots: &[PathBuf]) -> Result<PathBuf, InboxError> {
        let real = resolved_inside(&self.dir, roots)?;
        if is_link(&self.dir) {
            return Err(InboxError::Linked);
        }
        Ok(real)
    }

    /// The folder for `day` (`2026-12-22`), made if need be: its real path, which is
    /// inside one of `roots`. Nothing is made when the inbox itself is outside them or a
    /// link.
    pub fn day_dir(&self, day: &str, roots: &[PathBuf]) -> Result<PathBuf, InboxError> {
        self.checked(roots)?;
        let dir = self.dir.join(day);
        std::fs::create_dir_all(&dir).map_err(|_| InboxError::Unusable)?;
        let text = dir.to_str().ok_or(InboxError::Unusable)?;
        folders::real_inside(text, Path::new("."), roots).map_err(|error| match error {
            FolderError::OutsideRoots => InboxError::OutsideRoots,
            _ => InboxError::Unusable,
        })
    }

    /// Deletes the oldest files until `incoming` more bytes fit under the cap, and the day
    /// folders that were emptied; how many files went. A file larger than the cap never
    /// fits. Only the files directly inside day folders count and go: links are never
    /// followed, and anything else in the inbox, or outside it, is left alone. An inbox that
    /// is outside the roots or a link is refused before anything is read.
    pub fn make_room(&self, incoming: u64, roots: &[PathBuf]) -> Result<usize, InboxError> {
        if incoming > self.max_bytes {
            return Err(InboxError::TooLarge);
        }
        let dir = match self.checked(roots) {
            Err(InboxError::Unusable) => return Ok(0),
            checked => checked?,
        };
        let mut kept = Vec::new();
        collect(&dir, &mut kept);
        let mut total: u64 = kept.iter().map(|file| file.size).sum();
        kept.sort_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
        let mut removed = 0;
        for file in kept {
            if total.saturating_add(incoming) <= self.max_bytes {
                break;
            }
            if self.remove(&dir, &file.path).is_ok() {
                total = total.saturating_sub(file.size);
                removed += 1;
                // Only succeeds when the day folder is empty now.
                let _ = file.path.parent().map(std::fs::remove_dir);
            }
        }
        Ok(removed)
    }
}

/// Refuses an inbox `real` that is a root or the default folder, or that already holds
/// anything but day folders: the inbox is a folder of its own.
pub fn check_dedicated(
    real: &Path,
    roots: &[PathBuf],
    default_folder: &Path,
) -> Result<(), String> {
    let same = |other: &Path| std::fs::canonicalize(other).is_ok_and(|other| other == real);
    if roots.iter().any(|root| same(root)) || same(default_folder) {
        return Err(
            "files.inbox must be a folder of its own, not a root or the default folder".to_owned(),
        );
    }
    let Ok(entries) = std::fs::read_dir(real) else {
        return Ok(());
    };
    let is_day_folder = |entry: &std::fs::DirEntry| {
        entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_day(&entry.file_name())
    };
    if entries.flatten().all(|entry| is_day_folder(&entry)) {
        Ok(())
    } else {
        Err("files.inbox holds more than day folders; use an empty folder".to_owned())
    }
}

/// Deletes `file`, a file of a day folder of the inbox `dir` (its real path), after checking,
/// right before, that the inbox is still no link, the day folder is no link and still lies
/// directly in it, and the file is a plain file. No dependency here deletes relative to an
/// open folder handle, so a swap of the day folder between the last check and the delete
/// remains possible; it takes write access to the inbox, which is inside the roots.
fn remove(inbox: &Path, file: &Path) -> std::io::Result<()> {
    let refused = || std::io::Error::other("the inbox changed");
    let day = file.parent().ok_or_else(refused)?;
    let plain = |path: &Path, folder: bool| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir() == folder)
    };
    let under = std::fs::canonicalize(day).is_ok_and(|real| real.parent() == Some(inbox));
    if !(plain(inbox, true) && plain(day, true) && plain(file, false) && under) {
        return Err(refused());
    }
    std::fs::remove_file(file)
}

/// Whether `name` is a day folder's, `2026-12-22`.
pub fn is_day(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let digits = |range: std::ops::Range<usize>| {
        name.get(range)
            .is_some_and(|part| part.bytes().all(|b| b.is_ascii_digit()))
    };
    name.len() == 10
        && digits(0..4)
        && digits(5..7)
        && digits(8..10)
        && name.as_bytes()[4] == b'-'
        && name.as_bytes()[7] == b'-'
}

/// Whether `dir` is a link (a symlink or a junction): its real path is not where its
/// parent puts it.
fn is_link(dir: &Path) -> bool {
    let linked = std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink());
    let (Some(parent), Some(name), Ok(real)) =
        (dir.parent(), dir.file_name(), std::fs::canonicalize(dir))
    else {
        return linked;
    };
    let placed = std::fs::canonicalize(parent).map(|parent| parent.join(name));
    let same = |a: &Path, b: &Path| {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    };
    linked || placed.is_ok_and(|placed| !same(&placed, &real))
}

/// Adds the files directly inside the day folders of `dir` (not through links) to `kept`.
fn collect(dir: &Path, kept: &mut Vec<Kept>) {
    let Ok(days) = std::fs::read_dir(dir) else {
        return;
    };
    for day in days.flatten() {
        let is_folder = day.file_type().is_ok_and(|kind| kind.is_dir());
        if is_folder && is_day(&day.file_name()) {
            collect_day(&day.path(), kept);
        }
    }
}

/// Adds the files directly inside the day folder `day` to `kept`.
fn collect_day(day: &Path, kept: &mut Vec<Kept>) {
    let Ok(files) = std::fs::read_dir(day) else {
        return;
    };
    for entry in files.flatten() {
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if is_file {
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
        assert_eq!(
            inbox.make_room(100, std::slice::from_ref(&f.root)),
            Ok(0),
            "900 bytes fit 100 more"
        );
        assert_eq!(inbox.make_room(300, std::slice::from_ref(&f.root)), Ok(1));
        assert!(!old.exists() && middle.exists() && new.exists());
        assert!(!dir.join("2026-12-20").exists(), "the emptied day is gone");
        assert_eq!(inbox.make_room(600, std::slice::from_ref(&f.root)), Ok(1));
        assert!(!middle.exists() && new.exists());
        assert_eq!(
            inbox.make_room(1001, std::slice::from_ref(&f.root)),
            Err(InboxError::TooLarge)
        );
        assert!(new.exists(), "a file that never fits deletes nothing");
    }

    #[test]
    fn nothing_outside_the_inbox_is_touched() {
        let f = fixture();
        let neighbour = put(&f.root, "other", "keep.bin", 900, 900);
        let inbox = Inbox::new(f.root.join("in"), 100);
        assert_eq!(inbox.make_room(100, std::slice::from_ref(&f.root)), Ok(0));
        assert!(neighbour.exists());
        assert_eq!(
            Inbox::new(f.root.join("never-made"), 5).make_room(5, std::slice::from_ref(&f.root)),
            Ok(0)
        );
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
        assert_eq!(inbox.make_room(100, std::slice::from_ref(&f.root)), Ok(0));
        assert!(outside.exists());
    }

    #[test]
    fn only_the_files_of_day_folders_are_counted_and_deleted() {
        let f = fixture();
        let dir = f.root.join("in");
        let day = put(&dir, "2026-12-20", "old.bin", 400, 300);
        let stray = put(&dir, "notes", "keep.bin", 900, 900);
        let loose = dir.join("loose.bin");
        std::fs::write(&loose, vec![0_u8; 900]).unwrap();
        let deep = put(&dir.join("2026-12-20"), "sub", "deep.bin", 900, 900);
        let inbox = Inbox::new(dir, 500);
        assert_eq!(inbox.make_room(500, std::slice::from_ref(&f.root)), Ok(1));
        assert!(!day.exists());
        assert!(stray.exists() && loose.exists() && deep.exists());
    }

    #[test]
    fn day_names_are_dates() {
        for name in ["2026-12-22", "0000-00-00"] {
            assert!(is_day(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in [
            "2026-12-2",
            "2026_12_22",
            "notes",
            "20261222xx",
            "2026-12-2é",
        ] {
            assert!(!is_day(std::ffi::OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn an_inbox_outside_the_roots_deletes_nothing() {
        let f = fixture();
        let elsewhere = f.dir.mkdir("elsewhere");
        let file = put(&elsewhere, "2026-12-20", "a.bin", 900, 900);
        let inbox = Inbox::new(elsewhere, 100);
        assert_eq!(
            inbox.make_room(100, std::slice::from_ref(&f.root)),
            Err(InboxError::OutsideRoots)
        );
        assert!(file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_inbox_that_is_a_link_is_refused_and_nothing_behind_it_is_deleted() {
        let f = fixture();
        let elsewhere = f.dir.mkdir("elsewhere");
        let file = put(&elsewhere, "2026-12-20", "a.bin", 900, 900);
        std::os::unix::fs::symlink(&elsewhere, f.root.join("inbox")).unwrap();
        let inbox = Inbox::new(f.root.join("inbox"), 100);
        let roots = std::slice::from_ref(&f.root);
        assert!(inbox.make_room(100, roots).is_err());
        assert!(file.exists());
        // A link to a folder inside the roots is a link too.
        let inside = f.dir.mkdir("root/real");
        std::os::unix::fs::symlink(&inside, f.root.join("alias")).unwrap();
        let alias = Inbox::new(f.root.join("alias"), 100);
        assert_eq!(alias.make_room(1, roots), Err(InboxError::Linked));
        assert_eq!(alias.day_dir("2026-12-22", roots), Err(InboxError::Linked));
    }

    #[cfg(windows)]
    #[test]
    fn an_inbox_that_is_a_junction_is_refused_and_nothing_behind_it_is_deleted() {
        let f = fixture();
        let elsewhere = f.dir.mkdir("elsewhere");
        let file = put(&elsewhere, "2026-12-20", "a.bin", 900, 900);
        let link = f.root.join("inbox");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&elsewhere)
            .output();
        if !made.is_ok_and(|out| out.status.success()) {
            eprintln!("note: this host does not allow junctions; skipped");
            return;
        }
        let inbox = Inbox::new(link.clone(), 100);
        let roots = std::slice::from_ref(&f.root);
        assert!(inbox.make_room(100, roots).is_err());
        assert!(inbox.day_dir("2026-12-22", roots).is_err());
        assert!(file.exists());
        let _ = std::fs::remove_dir(&link);
    }

    #[test]
    fn a_file_is_only_deleted_when_its_folder_still_lies_directly_in_the_inbox() {
        let f = fixture();
        let inbox = f.root.join("in");
        let real = std::fs::canonicalize(f.dir.mkdir("root/in")).unwrap();
        let ok = put(&inbox, "2026-12-20", "a.bin", 5, 0);
        let deep = put(&inbox.join("2026-12-20"), "sub", "b.bin", 5, 0);
        let elsewhere = put(&f.root, "other", "c.bin", 5, 0);
        assert!(remove(&real, &deep).is_err() && deep.exists());
        assert!(remove(&real, &elsewhere).is_err() && elsewhere.exists());
        assert!(remove(&real, &inbox.join("2026-12-20")).is_err());
        assert!(remove(&real, &ok).is_ok() && !ok.exists());
    }
}
