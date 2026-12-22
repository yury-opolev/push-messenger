//! The `files` section of `config.json`: where the owner's files are saved and how much of
//! them is kept.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::inbox::{self, InboxError};

/// The inbox folder when `files.inbox` is not set, inside the default folder.
pub const DEFAULT_INBOX: &str = ".push-inbox";

/// The inbox's size when `files.inbox_max_bytes` is not set: 1 GiB.
pub const DEFAULT_INBOX_BYTES: u64 = 1024 * 1024 * 1024;

/// What `config.json` says about files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesConfig {
    /// The folder the owner's files are saved in, one folder for each day: inside `roots`;
    /// a relative path is relative to `default_folder`. Default: `.push-inbox`.
    #[serde(default)]
    pub inbox: Option<PathBuf>,
    /// The most bytes the inbox keeps; before a file is saved the oldest files go until it
    /// fits. Default: 1 GiB.
    #[serde(default)]
    pub inbox_max_bytes: Option<u64>,
}

/// Where the files go and how much is kept, as the core uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesSetup {
    pub inbox: PathBuf,
    pub max_bytes: u64,
    /// The bridge's own folder for the copies of files to send, outside the roots.
    pub staging: PathBuf,
}

impl FilesConfig {
    /// The setup for a bridge whose default folder is `default_folder`, staging copies in
    /// `staging`.
    pub fn setup(&self, default_folder: &Path, staging: &Path) -> FilesSetup {
        let inbox = self.inbox.as_deref().unwrap_or(Path::new(DEFAULT_INBOX));
        FilesSetup {
            inbox: default_folder.join(inbox),
            max_bytes: self.inbox_max_bytes.unwrap_or(DEFAULT_INBOX_BYTES),
            staging: staging.to_owned(),
        }
    }

    /// [`FilesConfig::validate`] for a bridge with `roots` and `default_folder` (a relative
    /// one is relative to the first root); nothing to check without roots.
    pub fn check(&self, roots: &[PathBuf], default_folder: &Path) -> Result<(), String> {
        match roots.first() {
            Some(first) => self.validate(roots, &first.join(default_folder)),
            None => Ok(()),
        }
    }

    /// Refuses an inbox outside `roots` (symlinks resolved) and an inbox that cannot hold a
    /// file at all.
    pub fn validate(&self, roots: &[PathBuf], default_folder: &Path) -> Result<(), String> {
        if self.inbox_max_bytes == Some(0) {
            return Err("files.inbox_max_bytes must be at least 1".to_owned());
        }
        let setup = self.setup(default_folder, Path::new("staging"));
        match inbox::resolved_inside(&setup.inbox, roots) {
            Ok(real) => inbox::check_dedicated(&real, roots, default_folder),
            Err(InboxError::OutsideRoots) => Err("files.inbox is outside the roots".to_owned()),
            Err(_) => Err("files.inbox is not a usable folder".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn config(inbox: Option<&str>) -> FilesConfig {
        FilesConfig {
            inbox: inbox.map(PathBuf::from),
            inbox_max_bytes: None,
        }
    }

    #[test]
    fn the_inbox_is_inside_the_default_folder_unless_said_otherwise() {
        let work = Path::new("/roots/work");
        let setup = config(None).setup(work, Path::new("s"));
        assert_eq!(setup.inbox, work.join(DEFAULT_INBOX));
        assert_eq!(setup.max_bytes, DEFAULT_INBOX_BYTES);
        let custom = FilesConfig {
            inbox: Some("in".into()),
            inbox_max_bytes: Some(7),
        };
        assert_eq!(custom.setup(work, Path::new("s")).inbox, work.join("in"));
        assert_eq!(custom.setup(work, Path::new("s")).max_bytes, 7);
    }

    #[test]
    fn an_inbox_outside_the_roots_is_refused_at_config() {
        let dir = TestDir::new();
        let root = dir.mkdir("root");
        dir.mkdir("elsewhere");
        let roots = vec![root.clone()];
        assert_eq!(config(None).validate(&roots, &root), Ok(()));
        assert_eq!(config(Some("deep/new")).validate(&roots, &root), Ok(()));
        let outside = config(Some("../elsewhere"));
        assert_eq!(
            outside.validate(&roots, &root),
            Err("files.inbox is outside the roots".to_owned())
        );
        let absolute = config(Some(dir.path().join("elsewhere").to_str().unwrap()));
        assert!(absolute.validate(&roots, &root).is_err());
        let empty = FilesConfig {
            inbox_max_bytes: Some(0),
            ..config(None)
        };
        assert!(empty.validate(&roots, &root).is_err());
    }

    #[test]
    fn an_inbox_that_is_a_root_the_default_folder_or_not_its_own_is_refused() {
        let dir = TestDir::new();
        let root = dir.mkdir("root");
        let work = dir.mkdir("root/work");
        std::fs::write(work.join("code.rs"), b"fn main() {}").unwrap();
        let roots = vec![root.clone()];
        for inbox in [".", "..", "", "../work"] {
            let said = config(Some(inbox));
            let refused = said.validate(&roots, &work);
            assert!(refused.is_err(), "{inbox:?}: {refused:?}");
        }
        assert!(config(Some("../..")).validate(&roots, &work).is_err());
        let own = dir.mkdir("root/work/inbox/2026-12-22");
        std::fs::write(own.join("a.txt"), b"a").unwrap();
        assert_eq!(config(Some("inbox")).validate(&roots, &work), Ok(()));
        std::fs::write(work.join("inbox").join("stray.txt"), b"x").unwrap();
        let mixed = config(Some("inbox")).validate(&roots, &work);
        assert!(mixed.unwrap_err().contains("more than day folders"));
    }

    #[test]
    fn unknown_keys_are_refused() {
        let parsed: Result<FilesConfig, _> = serde_json::from_str(r#"{"inbox": "in", "x": 1}"#);
        assert!(parsed.is_err());
        let parsed: FilesConfig = serde_json::from_str(r#"{"inbox_max_bytes": 5}"#).unwrap();
        assert_eq!(parsed.inbox_max_bytes, Some(5));
    }
}
