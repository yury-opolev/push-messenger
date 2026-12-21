//! The startup check of the storage lock (docs/audit-trail.md, "The storage lock").
//!
//! push-audit cannot set a lock on the archive. The operator sets a retention policy on the
//! container or bucket, and push-audit must prove it before it runs. The stores differ: S3
//! Object Lock keeps versions instead of refusing a write, and Azure and GCS answer a locked
//! object with their own errors. This stage verifies none of them yet, so push-audit refuses
//! an S3, Azure or GCS archive. A store of local files cannot be locked at all. It runs only
//! with the development override, and each drain session then records `archive.unverified`.
//!
//! [`probe`] is the check that a verified backend will run: it writes a probe object and
//! expects its overwrite and delete to fail with the backend's own refusal.

use push_audit::record::Timestamp;
use uuid::Uuid;

use crate::sink::{SinkError, TrailStore};

/// The folder of the probe objects in the archive.
pub const PROBE_FOLDER: &str = "lock-probe";

/// The kind of store an archive URL names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Files,
    S3,
    Azure,
    Gcs,
}

impl Backend {
    /// The backend of a store URL, by its scheme. `None` for any other URL.
    pub fn of(url: &str) -> Option<Backend> {
        let scheme = url.split_once("://")?.0;
        match scheme {
            "file" => Some(Backend::Files),
            "s3" => Some(Backend::S3),
            "https" | "az" | "azure" => Some(Backend::Azure),
            "gs" | "gcs" => Some(Backend::Gcs),
            _ => None,
        }
    }

    /// The name that records and errors use.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Files => "file",
            Backend::S3 => "s3",
            Backend::Azure => "azure",
            Backend::Gcs => "gcs",
        }
    }
}

/// Why the archive does not prove its lock. No message shows a URL.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error(
        "WORM verification for {0} is not yet supported (S7d); push-audit refuses this archive"
    )]
    Unsupported(&'static str),
    #[error(
        "a store of local files cannot be locked; set PUSH_AUDIT_UNLOCKED_ARCHIVE=1 to run \
         with it, for development only"
    )]
    NotLockable,
    #[error("the archive URL names no known store")]
    Unknown,
    #[error("the archive cannot take the lock probe: {0}")]
    Write(SinkError),
    #[error(
        "the archive let the lock probe be {0}; set a retention policy on the container or \
         bucket (docs/audit-trail.md)"
    )]
    Unlocked(&'static str),
    #[error("the archive failed the lock probe without refusing it: {0}")]
    Inconclusive(SinkError),
    #[error("the lock probe changed or vanished although the archive refused to change it")]
    Changed,
}

/// Decides whether push-audit may run with the archive at `url`. Only a store of local files
/// with the development override passes, unverified.
pub fn check(url: &str, unlocked_override: bool) -> Result<Backend, LockError> {
    match Backend::of(url).ok_or(LockError::Unknown)? {
        Backend::Files if unlocked_override => Ok(Backend::Files),
        Backend::Files => Err(LockError::NotLockable),
        other => Err(LockError::Unsupported(other.name())),
    }
}

/// Proves that `archive` refuses to overwrite or delete an object. `refused` tells the
/// backend's own refusal from any other failure, which proves nothing. Returns the probe's
/// name.
pub async fn probe(
    archive: &TrailStore,
    refused: fn(&SinkError) -> bool,
    now: Timestamp,
) -> Result<String, LockError> {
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
    let overwrite = archive.overwrite(&name, b"overwritten".to_vec()).await;
    expect_refusal(overwrite, refused, "overwritten")?;
    expect_refusal(archive.delete(&name).await, refused, "deleted")?;
    match archive.read(&name).await {
        Ok(Some(found)) if found.as_ref() == content.as_slice() => Ok(name),
        _ => Err(LockError::Changed),
    }
}

fn expect_refusal(
    attempt: Result<(), SinkError>,
    refused: fn(&SinkError) -> bool,
    change: &'static str,
) -> Result<(), LockError> {
    match attempt {
        Ok(()) => Err(LockError::Unlocked(change)),
        Err(error) if refused(&error) => Ok(()),
        Err(error) => Err(LockError::Inconclusive(error)),
    }
}

#[cfg(test)]
mod tests;
