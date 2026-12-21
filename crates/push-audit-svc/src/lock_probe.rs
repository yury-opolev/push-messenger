//! The startup check of the storage lock (docs/audit-trail.md, "The storage lock").
//!
//! push-audit cannot set a lock on the archive. The operator sets a retention policy on the
//! container or bucket. So at start, push-audit writes a small probe object into the archive
//! and tries to overwrite and then delete it. Both must fail, and the probe must read back
//! unchanged. Otherwise push-audit refuses to run, unless a development override says so.
//! The probe stays in the archive, as the lock demands.

use push_audit::record::Timestamp;
use uuid::Uuid;

use crate::sink::{SinkError, TrailStore};

/// The folder of the probe objects in the archive.
pub const PROBE_FOLDER: &str = "lock-probe";

/// Why the archive does not prove its lock. No message shows a URL.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("the archive cannot take the lock probe: {0}")]
    Write(SinkError),
    #[error(
        "the archive let the lock probe be {0}; set a retention policy on the container or \
         bucket (docs/audit-trail.md)"
    )]
    Unlocked(&'static str),
    #[error("the lock probe changed or vanished although the archive refused to change it")]
    Changed,
}

/// Proves that `archive` refuses to overwrite or delete an object. Returns the probe's name.
pub async fn probe(archive: &TrailStore, now: Timestamp) -> Result<String, LockError> {
    let name = format!(
        "{PROBE_FOLDER}/{}-{}.probe",
        now.0.format("%Y%m%dT%H%M%S%.6fZ"),
        Uuid::new_v4()
    );
    let content = format!("push-audit lock probe {name}").into_bytes();
    archive
        .create(&name, content.clone())
        .await
        .map_err(LockError::Write)?;
    if archive
        .overwrite(&name, b"overwritten".to_vec())
        .await
        .is_ok()
    {
        return Err(LockError::Unlocked("overwritten"));
    }
    if archive.delete(&name).await.is_ok() {
        return Err(LockError::Unlocked("deleted"));
    }
    match archive.read(&name).await {
        Ok(Some(found)) if found.as_ref() == content.as_slice() => Ok(name),
        _ => Err(LockError::Changed),
    }
}

#[cfg(test)]
mod tests;
