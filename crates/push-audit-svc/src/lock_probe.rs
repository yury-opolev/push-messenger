//! The startup check of the storage lock (docs/audit-trail.md, "The storage lock").
//!
//! push-audit cannot set a lock on the archive. The operator sets a retention policy on the
//! container or bucket, and push-audit must prove it before it runs. The stores differ: S3
//! Object Lock keeps versions instead of refusing a write, an Azure container with
//! version-level immutability keeps versions and refuses a delete. [`canary::verify`] proves
//! the lock of each of them. A GCS sink is not implemented yet, so a GCS archive fails closed
//! at start. A store of local files cannot be locked at all. It runs only with the development override, and each drain
//! session then records `archive.unverified`.

pub mod canary;

use push_audit::Retention;
use push_audit::record::Timestamp;
use uuid::Uuid;

use crate::config::UNLOCKED_ARCHIVE;
use crate::sink::bucket::Provider;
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

    /// The provider whose lock push-audit verifies. `None` for local files and GCS.
    pub fn provider(self) -> Option<Provider> {
        match self {
            Backend::Files | Backend::Gcs => None,
            Backend::S3 => Some(Provider::S3),
            Backend::Azure => Some(Provider::Azure),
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
        "a store of local files cannot be locked; set PUSH_AUDIT_UNLOCKED_ARCHIVE=1 to run \
         with it, for development only"
    )]
    NotLockable,
    #[error("the archive URL names no known store")]
    Unknown,
    #[error(
        "GCS sink not implemented yet; push-audit refuses a GCS archive \
         (docs/audit-trail.md#the-storage-lock)"
    )]
    GcsNotImplemented,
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
    #[error("the archive keeps no object versions; {hint}", hint = .0.versioning())]
    NotVersioned(Provider),
    #[error("{0}; {setting} (docs/audit-trail.md#the-storage-lock)", setting = .1.lock_setting())]
    Shortfall(canary::Shortfall, Provider),
    #[error("a delete marker hid the lock probe, but the archive's reader did not refuse it")]
    Unpinned,
    #[error("the archive has no legal hold; audit.retention.legalHold needs an Azure archive")]
    NoLegalHold,
    #[error(
        "the archive did not keep the legal hold on the lock probe; \
         {right} (docs/audit-trail.md#legal-hold)",
        right = Provider::Azure.hold_right()
    )]
    HoldIgnored,
}

/// What the archive's lock must hold.
#[derive(Clone, Copy, Debug)]
pub struct Demand {
    /// The development override, which lets a store of local files run unverified.
    pub unlocked_override: bool,
    /// The days that each object must stay locked.
    pub days: i64,
    pub now: Timestamp,
    /// A legal hold is on: the archive must keep a hold on the probe.
    pub legal_hold: bool,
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
    let backend = check(url, demand.unlocked_override)?;
    let Some(provider) = backend.provider() else {
        tracing::warn!(
            backend = backend.name(),
            "{UNLOCKED_ARCHIVE}=1: NOTHING PROVES THAT THE ARCHIVE REFUSES CHANGES; each \
             session records archive.unverified; use it for development only"
        );
        return Ok((backend, None));
    };
    let probe = canary::verify(archive, provider, demand.days, demand.now).await?;
    if demand.legal_hold {
        canary::legal_hold(archive, &probe).await?;
    }
    let days = demand.days;
    tracing::info!(
        backend = backend.name(),
        probe,
        days,
        "the archive's lock is verified"
    );
    Ok((backend, Some(probe)))
}

/// Decides whether push-audit may run with the archive at `url`. An S3 or Azure archive
/// passes, to be verified. A GCS archive fails closed. A store of local files passes only
/// with the development override, unverified.
pub fn check(url: &str, unlocked_override: bool) -> Result<Backend, LockError> {
    match Backend::of(url).ok_or(LockError::Unknown)? {
        Backend::Files if unlocked_override => Ok(Backend::Files),
        Backend::Files => Err(LockError::NotLockable),
        Backend::Gcs => Err(LockError::GcsNotImplemented),
        cloud => Ok(cloud),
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

#[cfg(test)]
mod tests;
