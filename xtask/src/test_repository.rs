//! A throwaway git repository for tests. It lives in a temporary folder and every `git`
//! command runs through `run_git`, which removes the `GIT_*` variables a hook sets.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::git::run_git;

pub struct TestRepository {
    folder: TempDir,
}

impl TestRepository {
    /// An empty repository with no settings from outside: no signing, no hooks.
    pub fn new() -> TestRepository {
        let folder = tempfile::tempdir().unwrap();
        run_git(folder.path(), &["init", "--quiet"]).unwrap();
        TestRepository { folder }
    }

    pub fn root(&self) -> &Path {
        self.folder.path()
    }

    /// Writes a file exactly as given, so a test chooses its own line endings.
    pub fn write(&self, path: &str, text: &str) {
        self.write_bytes(path, text.as_bytes());
    }

    pub fn write_bytes(&self, path: &str, bytes: &[u8]) {
        let full = self.root().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, bytes).unwrap();
    }

    /// Puts a file that is already written into the index.
    pub fn stage(&self, path: &str) {
        run_git(self.root(), &["add", "--", path]).unwrap();
    }

    pub fn remove(&self, path: &str) {
        fs::remove_file(self.root().join(path)).unwrap();
    }

    /// Renames a tracked file with `git mv`: the rename is staged, not committed.
    pub fn move_file(&self, from: &str, to: &str) {
        let target = self.root().join(to);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        run_git(self.root(), &["mv", "--", from, to]).unwrap();
    }

    /// Writes the file and puts it in the index.
    pub fn track(&self, path: &str, text: &str) {
        self.write(path, text);
        self.stage(path);
    }

    /// Commits everything that is tracked and returns the full id of the commit.
    pub fn commit_all(&self, message: &str) -> String {
        run_git(self.root(), &["add", "--all"]).unwrap();
        let arguments = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--no-verify",
            "--allow-empty",
            "-m",
            message,
        ];
        run_git(self.root(), &arguments).unwrap();
        self.head()
    }

    pub fn head(&self) -> String {
        let printed = run_git(self.root(), &["rev-parse", "HEAD"]).unwrap();
        String::from_utf8(printed).unwrap().trim().to_string()
    }
}
