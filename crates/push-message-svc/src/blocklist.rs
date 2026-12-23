//! The optional blocklist of SHA-256 digests: a file an admin keeps, read again while the
//! service runs. A refused upload is `blocked_content`; a stored copy is not served.
//!
//! The file holds one digest in hex per line. Blank lines and text after `#` are ignored.
//! A file that cannot be read keeps the previous list, so a bad edit never empties it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// Why a blocklist file is refused.
#[derive(Debug, thiserror::Error)]
pub enum BlocklistError {
    #[error("cannot read the blocklist: {0}")]
    Read(#[from] std::io::Error),
    #[error("line {line} of the blocklist is not a SHA-256 digest in hex")]
    Digest { line: usize },
}

type Digest = [u8; 32];

/// The refused digests, shared by every request and replaced when the file changes.
#[derive(Debug, Default)]
pub struct HashBlocklist {
    path: Option<PathBuf>,
    digests: RwLock<Arc<HashSet<Digest>>>,
}

impl HashBlocklist {
    /// A blocklist that refuses nothing.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The blocklist in `path`. A file that cannot be read now is an error, so a service
    /// never starts without a list its admin asked for.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, BlocklistError> {
        let path = path.into();
        let digests = read(&path)?;
        Ok(Self {
            path: Some(path),
            digests: RwLock::new(Arc::new(digests)),
        })
    }

    /// Reads the file again and returns how many digests it holds. On an error the
    /// previous list stays.
    pub fn reload(&self) -> Result<usize, BlocklistError> {
        let Some(path) = &self.path else {
            return Ok(0);
        };
        let digests = read(path)?;
        let count = digests.len();
        *self.digests.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(digests);
        Ok(count)
    }

    /// Whether `sha256` is on the list.
    pub fn contains(&self, sha256: &[u8]) -> bool {
        let Ok(digest) = Digest::try_from(sha256) else {
            return false;
        };
        let digests = Arc::clone(&self.digests.read().unwrap_or_else(PoisonError::into_inner));
        digests.contains(&digest)
    }

    /// Reads the file again every `interval` until `shutdown`; `None` without a file.
    pub fn spawn(
        self: &Arc<Self>,
        interval: Duration,
        shutdown: CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.path.as_ref()?;
        let blocklist = Arc::clone(self);
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = ticker.tick() => {
                        let blocklist = Arc::clone(&blocklist);
                        let outcome = tokio::task::spawn_blocking(move || blocklist.reload()).await;
                        if let Ok(Err(error)) = outcome {
                            tracing::warn!(%error, "the hash blocklist was not reloaded");
                        }
                    }
                }
            }
        }))
    }
}

fn read(path: &Path) -> Result<HashSet<Digest>, BlocklistError> {
    let text = std::fs::read_to_string(path)?;
    let mut digests = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        let entry = line.split('#').next().unwrap_or_default().trim();
        if !entry.is_empty() {
            digests.insert(parse(entry).ok_or(BlocklistError::Digest { line: index + 1 })?);
        }
    }
    Ok(digests)
}

fn parse(hex: &str) -> Option<Digest> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0; 32];
    for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(digest)
}

#[cfg(test)]
mod tests;
