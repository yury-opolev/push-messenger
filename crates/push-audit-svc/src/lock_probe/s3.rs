//! The lock check of an S3 archive. S3 Object Lock does not refuse a new version or a delete
//! marker; it keeps each locked version. So the check proves three things. The bucket's
//! default retention is in compliance mode for at least the retention. A new object gets that
//! retention, and its version stays readable and locked after a delete and an overwrite. A
//! delete marker makes the archive's reader refuse the object instead of missing it.

use chrono::{DateTime, Duration, Utc};
use push_audit::record::Timestamp;

use super::{LockError, probe_content, probe_name};
use crate::sink::bucket::{LockConfiguration, Retention, VersionDelete};
use crate::sink::{SinkError, TrailStore, VersionedBucket};

/// The only retention mode that nobody, not even the account's root user, can shorten.
const COMPLIANCE: &str = "COMPLIANCE";

/// How far the bucket's clock may be behind push-audit's.
const CLOCK_SKEW: Duration = Duration::minutes(5);

/// Why the Object Lock of a bucket does not keep the archive for the retention.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Shortfall {
    #[error("Object Lock is not enabled on the bucket")]
    NotEnabled,
    #[error("the bucket has no default retention")]
    NoDefault,
    #[error("the default retention is in {0} mode, not COMPLIANCE")]
    Mode(String),
    #[error("the default retention keeps objects {kept} days, less than {needed}")]
    Short { kept: i64, needed: i64 },
    #[error("the probe object has no retention")]
    NoRetention,
    #[error("the probe object is retained in {0} mode, not COMPLIANCE")]
    ObjectMode(String),
    #[error("the probe object is retained until {until}, before {needed}")]
    Expires {
        until: DateTime<Utc>,
        needed: DateTime<Utc>,
    },
}

/// Checks the bucket's Object Lock settings against the retention of `days`.
pub fn check_configuration(
    configuration: Option<&LockConfiguration>,
    days: i64,
) -> Result<(), Shortfall> {
    let configuration = configuration
        .filter(|configuration| configuration.enabled)
        .ok_or(Shortfall::NotEnabled)?;
    let mode = configuration.mode.as_deref().ok_or(Shortfall::NoDefault)?;
    if mode != COMPLIANCE {
        return Err(Shortfall::Mode(mode.into()));
    }
    let years = configuration.years.map(|years| years.saturating_mul(365));
    let kept = configuration.days.or(years).ok_or(Shortfall::NoDefault)?;
    match kept < days {
        true => Err(Shortfall::Short { kept, needed: days }),
        false => Ok(()),
    }
}

/// Checks the retention of one version: compliance mode until `needed` at least.
pub fn check_retention(
    retention: Option<&Retention>,
    needed: DateTime<Utc>,
) -> Result<(), Shortfall> {
    let retention = retention.ok_or(Shortfall::NoRetention)?;
    if retention.mode != COMPLIANCE {
        return Err(Shortfall::ObjectMode(retention.mode.clone()));
    }
    match retention.retain_until < needed {
        true => Err(Shortfall::Expires {
            until: retention.retain_until,
            needed,
        }),
        false => Ok(()),
    }
}

/// Proves that the S3 archive keeps each object for `days` at `now`. Returns the probe's
/// name. The probe object stays in the archive, locked, under `lock-probe/`.
pub async fn verify(archive: &TrailStore, days: i64, now: Timestamp) -> Result<String, LockError> {
    let bucket = archive.bucket().ok_or(LockError::NotVersioned)?;
    let configuration = bucket
        .lock_configuration()
        .await
        .map_err(LockError::Inconclusive)?;
    check_configuration(configuration.as_ref(), days).map_err(LockError::Shortfall)?;
    let name = probe_name(now);
    let content = probe_content(&name);
    let original = archive
        .create_version(&name, content.clone())
        .await
        .map_err(LockError::Write)?
        .ok_or(LockError::NotVersioned)?;
    let canary = Canary {
        archive,
        bucket: bucket.as_ref(),
        name,
        original,
        content,
        needed: now.0 + Duration::days(days) - CLOCK_SKEW,
    };
    canary.kept().await?;
    canary.hidden_but_refused().await?;
    canary.overwritten().await?;
    canary.version_kept_from_delete().await?;
    canary.kept().await?;
    Ok(canary.name)
}

/// The probe object and its first version.
struct Canary<'store> {
    archive: &'store TrailStore,
    bucket: &'store dyn VersionedBucket,
    name: String,
    original: String,
    content: Vec<u8>,
    needed: DateTime<Utc>,
}

impl Canary<'_> {
    /// The first version is locked long enough and reads back unchanged.
    async fn kept(&self) -> Result<(), LockError> {
        let retention = self.bucket.retention(&self.name, &self.original).await;
        let retention = retention.map_err(LockError::Inconclusive)?;
        check_retention(retention.as_ref(), self.needed).map_err(LockError::Shortfall)?;
        match self.archive.read_version(&self.name, &self.original).await {
            Ok(Some(found)) if found.as_ref() == self.content.as_slice() => Ok(()),
            _ => Err(LockError::Changed),
        }
    }

    /// An overwrite must add a new version and keep the first.
    async fn overwritten(&self) -> Result<(), LockError> {
        let written = self
            .archive
            .overwrite(&self.name, b"overwritten".to_vec())
            .await;
        match written.map_err(LockError::Inconclusive)? {
            Some(version) if version != self.original => Ok(()),
            _ => Err(LockError::Unlocked("overwritten")),
        }
    }

    /// Deleting the first version for good must be refused.
    async fn version_kept_from_delete(&self) -> Result<(), LockError> {
        let deleted = self.bucket.delete_version(&self.name, &self.original).await;
        match deleted.map_err(LockError::Inconclusive)? {
            VersionDelete::Refused => Ok(()),
            VersionDelete::Deleted => Err(LockError::Unlocked("deleted")),
        }
    }

    /// A delete adds a delete marker. The archive's reader must then refuse the object.
    async fn hidden_but_refused(&self) -> Result<(), LockError> {
        let hidden = self.archive.delete(&self.name).await;
        hidden.map_err(LockError::Inconclusive)?;
        match self.archive.read(&self.name).await {
            Err(SinkError::Shadowed(_)) => Ok(()),
            _ => Err(LockError::Unpinned),
        }
    }
}

#[cfg(test)]
mod tests;
