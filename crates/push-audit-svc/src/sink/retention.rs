//! The retention of each archive object. A bucket's default retention can be changed or
//! removed later, so an archive object is not trusted because the bucket was locked at start.
//! Before push-audit relies on an object, it checks the retention of the object's only
//! version: compliance mode, until at least its write time plus the retention.

use chrono::{DateTime, Duration, Utc};

use super::SinkError;
use super::bucket::{self, Retention, VersionedBucket};

/// The only retention mode that nobody, not even the account's root user, can shorten.
pub const COMPLIANCE: &str = "COMPLIANCE";

/// How far the bucket's clock may differ from push-audit's, or round the times it reports.
pub const CLOCK_SKEW: Duration = Duration::minutes(5);

/// Why a bucket or an object is not locked for the retention.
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
    #[error("the object has no retention")]
    NoRetention,
    #[error("the object is retained in {0} mode, not COMPLIANCE")]
    ObjectMode(String),
    #[error("the object is retained until {until}, before {needed}")]
    Expires {
        until: DateTime<Utc>,
        needed: DateTime<Utc>,
    },
    #[error("the bucket reports no write time for the object")]
    NoTime,
    #[error("the object is missing")]
    Missing,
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

/// Checks that `pinned`, the version that was read or written, is still the only version of
/// the object `name`, and is retained in compliance mode for `days` from its write time.
pub async fn check_locked(
    bucket: &dyn VersionedBucket,
    name: &str,
    pinned: &str,
    days: i64,
) -> Result<(), SinkError> {
    let unlocked = |shortfall: Shortfall| SinkError::Unlocked {
        name: name.into(),
        reason: shortfall.to_string(),
    };
    let versions = bucket.versions(name).await?;
    let version = bucket::sole(&versions, name)?.ok_or_else(|| unlocked(Shortfall::Missing))?;
    if version.version != pinned {
        return Err(SinkError::Shadowed(name.into()));
    }
    let written = version.written.ok_or_else(|| unlocked(Shortfall::NoTime))?;
    let retention = bucket.retention(name, &version.version).await?;
    let needed = written + Duration::days(days) - CLOCK_SKEW;
    check_retention(retention.as_ref(), needed).map_err(unlocked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

    fn retention(mode: &str, until: &str) -> Retention {
        Retention {
            mode: mode.into(),
            retain_until: until.parse().unwrap(),
        }
    }

    #[test]
    fn a_version_must_be_retained_in_compliance_mode_long_enough() {
        let needed = "2027-12-21T04:55:00Z".parse().unwrap();
        let early = retention(COMPLIANCE, "2027-12-21T04:54:59Z");
        let cases = [
            (None, Err(Shortfall::NoRetention)),
            (
                Some(retention("GOVERNANCE", "2030-01-01T00:00:00Z")),
                Err(Shortfall::ObjectMode("GOVERNANCE".into())),
            ),
            (
                Some(early.clone()),
                Err(Shortfall::Expires {
                    until: early.retain_until,
                    needed,
                }),
            ),
            (Some(retention(COMPLIANCE, "2027-12-21T04:55:00Z")), Ok(())),
        ];
        for (kept, expected) in cases {
            assert_eq!(check_retention(kept.as_ref(), needed), expected, "{kept:?}");
        }
    }

    #[tokio::test]
    async fn each_object_is_checked_against_its_own_write_time() {
        let (store, fake) = FakeVersionedBucket::store(Settings::default());
        store.create("days/a", b"one".to_vec()).await.unwrap();

        assert!(
            check_locked(fake.as_ref(), "days/a", "1", 365)
                .await
                .is_ok()
        );
        let longer = check_locked(fake.as_ref(), "days/a", "1", 366)
            .await
            .unwrap_err();
        let missing = check_locked(fake.as_ref(), "days/b", "1", 365)
            .await
            .unwrap_err();

        assert!(longer.to_string().contains("retained until"), "{longer}");
        assert!(missing.to_string().contains("missing"), "{missing}");
        let other = check_locked(fake.as_ref(), "days/a", "7", 365).await;
        assert!(matches!(other, Err(SinkError::Shadowed(_))), "{other:?}");
        let (store, fake) = FakeVersionedBucket::store(Settings {
            retention: None,
            ..Settings::default()
        });
        store.create("days/a", b"one".to_vec()).await.unwrap();
        let unretained = check_locked(fake.as_ref(), "days/a", "1", 1)
            .await
            .unwrap_err();
        assert!(
            matches!(unretained, SinkError::Unlocked { .. }),
            "{unretained}"
        );
        let (store, fake) = FakeVersionedBucket::store(Settings {
            written: None,
            ..Settings::default()
        });
        store.create("days/a", b"one".to_vec()).await.unwrap();
        let timeless = check_locked(fake.as_ref(), "days/a", "1", 1)
            .await
            .unwrap_err();
        assert!(timeless.to_string().contains("no write time"), "{timeless}");
    }
}
