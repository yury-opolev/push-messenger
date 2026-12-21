//! Making the changes of a store of local files durable.

use std::fs::{File, OpenOptions};
use std::path::PathBuf;

/// The step after a write or delete that makes it survive a crash.
pub trait Durability: Send + Sync + std::fmt::Debug {
    /// Makes the object `name` durable after it was created, or its removal after it was
    /// deleted. It blocks, so callers run it off the async threads.
    fn sync(&self, name: &str, created: bool) -> std::io::Result<()>;
}

/// The local files under `root`.
#[derive(Debug)]
pub struct Files {
    pub root: PathBuf,
}

impl Durability for Files {
    /// Syncs a created file and its folders, or the folders of a deleted file. Folders can be
    /// synced only on Unix; elsewhere the file's own sync has to do.
    fn sync(&self, name: &str, created: bool) -> std::io::Result<()> {
        let path = self.root.join(name);
        if created {
            // Windows syncs only a file opened for writing.
            OpenOptions::new().write(true).open(&path)?.sync_all()?;
        }
        if cfg!(unix) {
            let folders = path.ancestors().skip(1);
            for folder in folders.take_while(|folder| folder.starts_with(&self.root)) {
                File::open(folder)?.sync_all()?;
            }
        }
        Ok(())
    }
}
