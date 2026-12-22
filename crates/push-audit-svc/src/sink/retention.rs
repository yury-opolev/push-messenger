//! The retention of each archive object. A bucket's default lock can be changed later, so an
//! archive object is not trusted because the bucket was locked at start. Before push-audit
//! relies on an object, it checks the retention of the object's only version: the provider's
//! locked mode, until at least its write time plus the retention. A locked version whose
//! retention is too short, such as one written while the default was shorter, gets its
//! retention extended in place. A locked retention can be extended, never shortened.

use chrono::{DateTime, Duration, Utc};

use super::SinkError;
use super::bucket::{self, Extension, Provider, Retention, VersionedBucket};

/// The only S3 retention mode that nobody, not even the account's root user, can shorten.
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
    #[error("the container does not support version-level immutability")]
    NotVersionLevel,
    #[error("the object has no retention")]
    NoRetention,
    #[error("the object is retained in {mode} mode, not {locked}")]
    ObjectMode { mode: String, locked: &'static str },
    #[error("the object is retained until {until}, before {needed}")]
    Expires {
        until: DateTime<Utc>,
        needed: DateTime<Utc>,
    },
    #[error("the bucket reports no write time for the object")]
    NoTime,
    #[error("the object is missing")]
    Missing,
    #[error("its retention is too short and the bucket refused to extend it; {0}")]
    NotExtended(&'static str),
}

/// Checks the retention of one version: the `provider`'s locked mode until `needed` at least.
pub fn check_retention(
    retention: Option<&Retention>,
    needed: DateTime<Utc>,
    provider: Provider,
) -> Result<(), Shortfall> {
    let retention = retention.ok_or(Shortfall::NoRetention)?;
    let locked = provider.locked_mode();
    if retention.mode != locked {
        let mode = retention.mode.clone();
        return Err(Shortfall::ObjectMode { mode, locked });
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
/// the object `name`, and is locked for `days` from its write time.
pub async fn check_locked(
    bucket: &dyn VersionedBucket,
    name: &str,
    pinned: &str,
    days: i64,
) -> Result<(), SinkError> {
    let unlocked = |shortfall| unlocked(name, shortfall);
    let versions = bucket.versions(name).await?;
    let version = bucket::sole(&versions, name)?.ok_or_else(|| unlocked(Shortfall::Missing))?;
    if version.version != pinned {
        return Err(SinkError::Shadowed(name.into()));
    }
    let written = version.written.ok_or_else(|| unlocked(Shortfall::NoTime))?;
    let retention = bucket.retention(name, pinned).await?;
    let until = written + Duration::days(days);
    match check_retention(retention.as_ref(), until - CLOCK_SKEW, bucket.provider()) {
        Err(Shortfall::Expires { .. }) => extend(bucket, name, pinned, until).await,
        checked => checked.map_err(unlocked),
    }
}

/// Extends the locked retention of `version` to `until`, then checks it again.
async fn extend(
    bucket: &dyn VersionedBucket,
    name: &str,
    version: &str,
    until: DateTime<Utc>,
) -> Result<(), SinkError> {
    let provider = bucket.provider();
    if bucket.extend_retention(name, version, until).await? == Extension::Refused {
        let right = provider.extension_right();
        return Err(unlocked(name, Shortfall::NotExtended(right)));
    }
    let retention = bucket.retention(name, version).await?;
    check_retention(retention.as_ref(), until - CLOCK_SKEW, provider)
        .map_err(|short| unlocked(name, short))?;
    tracing::warn!(object = name, %until, "extended the short retention of an archive object");
    Ok(())
}

fn unlocked(name: &str, shortfall: Shortfall) -> SinkError {
    SinkError::Unlocked {
        name: name.into(),
        reason: shortfall.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::fake_bucket::{DeleteAnswer, FakeVersionedBucket, Settings};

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
                Err(Shortfall::ObjectMode {
                    mode: "GOVERNANCE".into(),
                    locked: COMPLIANCE,
                }),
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
            let checked = check_retention(kept.as_ref(), needed, Provider::S3);
            assert_eq!(checked, expected, "{kept:?}");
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
        let missing = check_locked(fake.as_ref(), "days/b", "1", 365)
            .await
            .unwrap_err();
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

    #[tokio::test]
    async fn a_short_retention_in_compliance_mode_is_extended_in_place() {
        let (store, fake) = FakeVersionedBucket::store(Settings::default());
        store.create("days/a", b"one".to_vec()).await.unwrap();

        check_locked(fake.as_ref(), "days/a", "1", 400)
            .await
            .unwrap();

        let extended = fake.retention("days/a", "1").await.unwrap().unwrap();
        let written: DateTime<Utc> = "2026-12-21T05:00:00Z".parse().unwrap();
        assert_eq!(extended.retain_until, written + Duration::days(400));
        assert_eq!(extended.mode, COMPLIANCE);
    }

    #[tokio::test]
    async fn a_retention_that_cannot_be_extended_stops_with_the_right_to_grant() {
        let refusing = |extend| Settings {
            extend,
            ..Settings::default()
        };
        let governed = Settings {
            retention: Some(retention("GOVERNANCE", "2027-01-01T00:00:00Z")),
            ..Settings::default()
        };
        let mut refused = Vec::new();
        for settings in [
            refusing(DeleteAnswer::Refuse),
            refusing(DeleteAnswer::Fail),
            governed,
        ] {
            let (store, fake) = FakeVersionedBucket::store(settings);
            store
                .create("committed/0/2026-12-20.json", b"{}".to_vec())
                .await
                .unwrap();
            let name = "committed/0/2026-12-20.json";
            refused.push(
                check_locked(fake.as_ref(), name, "1", 400)
                    .await
                    .unwrap_err(),
            );
        }

        let message = refused[0].to_string();
        assert!(message.contains("committed/0/2026-12-20.json"), "{message}");
        assert!(message.contains("s3:PutObjectRetention"), "{message}");
        assert!(
            matches!(refused[1], SinkError::Request(_)),
            "{}",
            refused[1]
        );
        assert!(
            refused[2].to_string().contains("GOVERNANCE"),
            "{}",
            refused[2]
        );
    }
}
