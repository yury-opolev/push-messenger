//! The startup check of the storage lock (docs/audit-trail.md, "The storage lock").
//!
//! push-audit cannot set a lock on the archive. The operator sets a retention policy on the
//! container or bucket, and push-audit must prove it before it runs. The stores differ: S3
//! Object Lock keeps versions instead of refusing a write, and Azure and GCS answer a locked
//! object with their own errors. [`s3::verify`] proves the lock of an S3 archive. This stage
//! verifies no Azure or GCS archive yet, so push-audit refuses them. A store of local files
//! cannot be locked at all. It runs only with the development override, and each drain
//! session then records `archive.unverified`.
//!
//! [`probe`] is the check that a verified Azure or GCS backend will run: it writes a probe
//! object and expects its overwrite and delete to fail with the backend's own refusal.

pub mod s3;

use push_audit::Retention;
use push_audit::record::Timestamp;
use uuid::Uuid;

use crate::config::UNLOCKED_ARCHIVE;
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
        "WORM verification for {0} is not yet supported (S7e); push-audit refuses this archive"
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
    #[error("the archive keeps no object versions; enable S3 Object Lock on the bucket")]
    NotVersioned,
    #[error(
        "{0}; set a default retention in COMPLIANCE mode of at least the retention on the \
         bucket (docs/audit-trail.md)"
    )]
    Shortfall(s3::Shortfall),
    #[error("a delete marker hid the lock probe, but the archive's reader did not refuse it")]
    Unpinned,
}

/// What the archive's lock must hold.
#[derive(Clone, Copy, Debug)]
pub struct Demand {
    /// The development override, which lets a store of local files run unverified.
    pub unlocked_override: bool,
    /// The days that each object must stay locked.
    pub days: i64,
    pub now: Timestamp,
}

/// The days that the storage lock must keep each object: the longer of the two retentions,
/// because one bucket policy keeps every record.
pub fn lock_days(retention: &Retention) -> i64 {
    let days = retention.days.unwrap_or(0);
    days.max(retention.deleted_account_days.unwrap_or(0))
}

/// Decides whether push-audit may run with `archive`, at `url`, and proves its lock when it
/// can. Returns the backend and the name of the probe object, when there is one.
pub async fn verify(
    archive: &TrailStore,
    url: &str,
    demand: Demand,
) -> Result<(Backend, Option<String>), LockError> {
    match check(url, demand.unlocked_override)? {
        Backend::S3 => {
            let probe = s3::verify(archive, demand.days, demand.now).await?;
            let days = demand.days;
            tracing::info!(
                backend = "s3",
                probe,
                days,
                "the archive's lock is verified"
            );
            Ok((Backend::S3, Some(probe)))
        }
        other => {
            tracing::warn!(
                backend = other.name(),
                "{UNLOCKED_ARCHIVE}=1: NOTHING PROVES THAT THE ARCHIVE REFUSES CHANGES; each \
                 session records archive.unverified; use it for development only"
            );
            Ok((other, None))
        }
    }
}

/// Decides whether push-audit may run with the archive at `url`. An S3 archive passes, to be
/// verified. A store of local files passes only with the development override, unverified.
pub fn check(url: &str, unlocked_override: bool) -> Result<Backend, LockError> {
    match Backend::of(url).ok_or(LockError::Unknown)? {
        Backend::S3 => Ok(Backend::S3),
        Backend::Files if unlocked_override => Ok(Backend::Files),
        Backend::Files => Err(LockError::NotLockable),
        other => Err(LockError::Unsupported(other.name())),
    }
}

/// A new name for a probe object under [`PROBE_FOLDER`].
fn probe_name(now: Timestamp) -> String {
    format!(
        "{PROBE_FOLDER}/{}-{}.probe",
        now.0.format("%Y%m%dT%H%M%S%.6fZ"),
        Uuid::new_v4()
    )
}

fn probe_content(name: &str) -> Vec<u8> {
    format!("push-audit lock probe {name}").into_bytes()
}

/// Proves that `archive` refuses to overwrite or delete an object. `refused` tells the
/// backend's own refusal from any other failure, which proves nothing. Returns the probe's
/// name.
pub async fn probe(
    archive: &TrailStore,
    refused: fn(&SinkError) -> bool,
    now: Timestamp,
) -> Result<String, LockError> {
    let name = probe_name(now);
    let content = probe_content(&name);
    archive
        .create(&name, content.clone())
        .await
        .map_err(LockError::Write)?;
    let overwrite = archive.overwrite(&name, b"overwritten".to_vec()).await;
    let overwrite = overwrite.map(|_| ());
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
