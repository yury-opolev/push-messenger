//! The lock check of a cloud archive: S3 with Object Lock, or an Azure container with
//! version-level immutability.
//!
//! The stores answer a change differently. S3 adds a version or a delete marker, and Azure
//! adds a version and refuses a delete. So the check proves what holds for each provider.
//! The bucket's settings lock new objects for at least the retention, as far as the store
//! shows them. A new object gets a locked retention, and its first version stays readable
//! and locked after a delete and an overwrite. An overwrite is refused or adds a version. On
//! S3 a delete either is refused or makes the archive's reader refuse the object instead of
//! missing it. On Azure the delete must be refused (`BlobImmutableDueToPolicy`).

use chrono::{DateTime, Duration, Utc};
use push_audit::record::Timestamp;

use super::{LockError, probe_content, probe_name};
use crate::sink::bucket::{Change, LockConfiguration, LockSettings, Provider, VersionDelete};
pub use crate::sink::retention::Shortfall;
use crate::sink::retention::{CLOCK_SKEW, COMPLIANCE, check_retention};
use crate::sink::{SinkError, TrailStore, VersionedBucket};

/// Checks the bucket's settings against the retention of `days`. An Azure container shows
/// only whether it supports version-level immutability. Its default policy is proven by the
/// probe's own policy, because only the management API shows it.
pub fn check_settings(settings: &LockSettings, days: i64) -> Result<(), Shortfall> {
    match settings {
        LockSettings::ObjectLock(configuration) => {
            check_configuration(configuration.as_ref(), days)
        }
        LockSettings::VersionLevel(Some(false)) => Err(Shortfall::NotVersionLevel),
        LockSettings::VersionLevel(_) => Ok(()),
    }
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

/// Proves that the cloud archive keeps each object for `days` at `now`. `expected` is the
/// provider that the archive's URL names. Returns the probe's name. The probe object stays
/// in the archive, locked, under `lock-probe/`.
pub async fn verify(
    archive: &TrailStore,
    expected: Provider,
    days: i64,
    now: Timestamp,
) -> Result<String, LockError> {
    let bucket = archive.bucket().ok_or(LockError::NotVersioned(expected))?;
    let provider = bucket.provider();
    let settings = bucket
        .lock_settings()
        .await
        .map_err(LockError::Inconclusive)?;
    check_settings(&settings, days).map_err(|short| LockError::Shortfall(short, provider))?;
    let name = probe_name(now);
    let content = probe_content(&name);
    let original = archive
        .create_version(&name, content.clone())
        .await
        .map_err(LockError::Write)?
        .ok_or(LockError::NotVersioned(provider))?;
    let canary = Canary {
        archive,
        bucket: bucket.as_ref(),
        name,
        original,
        content,
        needed: now.0 + Duration::days(days) - CLOCK_SKEW,
    };
    canary.kept().await?;
    canary.deleted().await?;
    canary.overwritten().await?;
    canary.version_kept_from_delete().await?;
    canary.kept().await?;
    Ok(canary.name)
}

/// Proves that the archive keeps a legal hold: sets one on the first version of the probe
/// `name`, and reads it back, from the version and from the list.
pub async fn legal_hold(archive: &TrailStore, name: &str) -> Result<(), LockError> {
    let holder = archive.holder().ok_or(LockError::NoLegalHold)?;
    let bucket = archive.bucket().ok_or(LockError::NoLegalHold)?;
    let versions = bucket
        .versions(name)
        .await
        .map_err(LockError::Inconclusive)?;
    let first = versions
        .iter()
        .find(|version| version.name == name && !version.delete_marker)
        .ok_or(LockError::Changed)?;
    let version = first.version.clone();
    holder
        .set_hold(name, &version, true)
        .await
        .map_err(LockError::Inconclusive)?;
    let is_held = holder.held(name, &version).await;
    // The retention pass finds the holds in the list, so the list must show them too.
    let listed = holder.list(name).await;
    // The probe holds no record, so its hold is cleared: the pass never lists the probe folder.
    let released = holder.set_hold(name, &version, false).await;
    let is_held = is_held.map_err(LockError::Inconclusive)?;
    let listed = listed.map_err(LockError::Inconclusive)?;
    released.map_err(LockError::Inconclusive)?;
    match is_held
        && listed
            .iter()
            .any(|(one, held)| *held && one.version == version)
    {
        true => Ok(()),
        false => Err(LockError::HoldIgnored),
    }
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
        let provider = self.bucket.provider();
        let retention = self.bucket.retention(&self.name, &self.original).await;
        let retention = retention.map_err(LockError::Inconclusive)?;
        check_retention(retention.as_ref(), self.needed, provider)
            .map_err(|short| LockError::Shortfall(short, provider))?;
        match self.archive.read_version(&self.name, &self.original).await {
            Ok(Some(found)) if found.as_ref() == self.content.as_slice() => Ok(()),
            _ => Err(LockError::Changed),
        }
    }

    /// An overwrite must be refused, or add a new version and keep the first.
    async fn overwritten(&self) -> Result<(), LockError> {
        let written = self
            .bucket
            .replace(&self.name, b"overwritten".to_vec())
            .await;
        match written.map_err(LockError::Inconclusive)? {
            Change::Refused => Ok(()),
            Change::Done(Some(version)) if version != self.original => Ok(()),
            Change::Done(_) => Err(LockError::Unlocked("overwritten")),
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

    /// A plain delete must be refused. S3 may instead leave the first version, so that the
    /// archive's reader refuses the object as hidden. Azure has no delete markers, so a
    /// delete that it accepts removes the blob.
    async fn deleted(&self) -> Result<(), LockError> {
        let deleted = self.bucket.delete_current(&self.name).await;
        if deleted.map_err(LockError::Inconclusive)? == Change::Refused {
            return Ok(());
        }
        if self.bucket.provider() == Provider::Azure {
            return Err(LockError::Unlocked("deleted"));
        }
        match self.archive.read(&self.name).await {
            Err(SinkError::Hidden(_)) => Ok(()),
            _ => Err(LockError::Unpinned),
        }
    }
}

#[cfg(test)]
mod tests;
