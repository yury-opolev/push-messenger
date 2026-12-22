use std::path::{Path, PathBuf};

/// A private directory with bounded, no-follow reads and atomic private writes.
#[derive(Debug)]
pub struct PrivateDirectory {
    root: PathBuf,
}

impl PrivateDirectory {
    pub fn open(root: &Path) -> Result<Self, String> {
        super::files::prepare(root)?;
        let directory = Self {
            root: root.to_owned(),
        };
        directory.cleanup_temporary()?;
        Ok(directory)
    }

    fn path(&self, name: &str) -> Result<PathBuf, String> {
        if !matches!(name, "connections.jsonl" | "connections.1.jsonl") {
            return Err("Invalid diagnostics file.".into());
        }
        super::files::prepare(&self.root)?;
        Ok(self.root.join(name))
    }

    pub fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, String> {
        super::files::read_bounded(&self.path(name)?, limit)
            .map(|bytes| bytes.map(|bytes| bytes.to_vec()))
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        super::files::write_once(&self.path(name)?, bytes)
    }

    pub fn remove(&self, name: &str) -> Result<(), String> {
        super::files::remove_once(&self.path(name)?)
    }

    pub fn cleanup_temporary(&self) -> Result<(), String> {
        super::files::cleanup_temporary(&self.root, owned_temporary)
    }
}

fn owned_temporary(name: &str) -> bool {
    let Some(name) = name
        .strip_prefix("connections.1.")
        .or_else(|| name.strip_prefix("connections."))
    else {
        return false;
    };
    let Some(token) = name.strip_suffix(".tmp") else {
        return false;
    };
    token.len() == 22
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && matches!(token.as_bytes().last(), Some(b'A' | b'Q' | b'g' | b'w'))
}

#[cfg(test)]
mod tests;
