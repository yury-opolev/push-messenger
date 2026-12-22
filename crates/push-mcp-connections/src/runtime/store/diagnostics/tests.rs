use super::*;
use std::fs;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let root = std::env::current_dir().unwrap().join(format!(
            ".diagnostics-recovery-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn temporary(root: &Path, prefix: &str) -> PathBuf {
    root.join(format!(
        "{prefix}.{}.tmp",
        oauth2::CsrfToken::new_random().secret()
    ))
}

#[test]
fn interrupted_private_writes_are_removed_on_startup_without_broad_deletion() {
    let directory = Directory::new();
    let root = directory.0.join("diagnostics");
    let private = PrivateDirectory::open(&root).unwrap();
    private
        .write("connections.jsonl", b"committed current\n")
        .unwrap();
    private
        .write("connections.1.jsonl", b"committed previous\n")
        .unwrap();
    let current = temporary(&root, "connections");
    let previous = temporary(&root, "connections.1");
    let unrelated = temporary(&root, "notes");
    let malformed = root.join("connections.not-a-generated-token.tmp");
    for path in [&current, &previous, &unrelated, &malformed] {
        super::super::files::write(path, b"interrupted synthetic history").unwrap();
    }
    let restarted = PrivateDirectory::open(&root).unwrap();
    assert!(!current.exists() && !previous.exists());
    assert!(unrelated.exists() && malformed.exists());
    assert_eq!(
        restarted.read("connections.jsonl", 4096).unwrap().unwrap(),
        b"committed current\n"
    );
    assert_eq!(
        restarted
            .read("connections.1.jsonl", 4096)
            .unwrap()
            .unwrap(),
        b"committed previous\n"
    );
}

#[test]
fn temporary_cleanup_rejects_matching_directories_without_removing_them() {
    let directory = Directory::new();
    let root = directory.0.join("diagnostics");
    let private = PrivateDirectory::open(&root).unwrap();
    let path = temporary(&root, "connections");
    fs::create_dir(&path).unwrap();
    assert!(private.cleanup_temporary().is_err());
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn temporary_cleanup_never_follows_a_matching_symbolic_link() {
    let directory = Directory::new();
    let root = directory.0.join("diagnostics");
    let private = PrivateDirectory::open(&root).unwrap();
    let target = directory.0.join("untouched");
    super::super::files::write(&target, b"untouched synthetic data").unwrap();
    let link = temporary(&root, "connections");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(private.cleanup_temporary().is_err());
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read(target).unwrap(), b"untouched synthetic data");
}

/// The history is written where a line is logged, also on a thread that others wait for.
#[cfg(windows)]
#[test]
fn a_held_history_file_fails_at_once_and_stays() {
    use std::os::windows::fs::OpenOptionsExt;
    let directory = Directory::new();
    let private = PrivateDirectory::open(&directory.0.join("diagnostics")).unwrap();
    private.write("connections.jsonl", b"old\n").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // others may read, and neither replace nor remove
        .open(directory.0.join("diagnostics").join("connections.jsonl"))
        .unwrap();
    let start = std::time::Instant::now();
    assert!(private.write("connections.jsonl", b"new\n").is_err());
    assert!(private.remove("connections.jsonl").is_err());
    let waited = start.elapsed();
    drop(held);
    assert!(waited < std::time::Duration::from_millis(700), "{waited:?}");
    assert_eq!(
        private.read("connections.jsonl", 64).unwrap().unwrap(),
        b"old\n"
    );
}
