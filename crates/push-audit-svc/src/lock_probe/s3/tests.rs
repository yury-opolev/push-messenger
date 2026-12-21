//! The S3 lock check against `FakeVersionedBucket`. These tests show what push-audit does
//! with each answer of a bucket. They prove nothing about any provider's WORM storage.

use crate::sink::fake_bucket::{DeleteAnswer, FakeVersionedBucket, Settings, Versioning};

use super::*;

fn now() -> Timestamp {
    "2026-12-21T05:00:00Z".parse().unwrap()
}

fn lock(mode: Option<&str>, days: Option<i64>, years: Option<i64>) -> LockConfiguration {
    LockConfiguration {
        enabled: true,
        mode: mode.map(str::to_string),
        days,
        years,
    }
}

fn retention(mode: &str, until: &str) -> Retention {
    Retention {
        mode: mode.into(),
        retain_until: until.parse().unwrap(),
    }
}

#[tokio::test]
async fn a_bucket_that_keeps_each_version_locked_passes_and_keeps_the_probe() {
    let (store, _) = FakeVersionedBucket::store(Settings::default());

    let name = verify(&store, 365, now()).await.unwrap();

    assert!(
        name.starts_with("lock-probe/20261221T050000.000000Z-"),
        "{name}"
    );
    assert!(matches!(
        store.read(&name).await,
        Err(SinkError::Shadowed(_))
    ));
    let listed = store.list("lock-probe").await.unwrap();
    assert_eq!(listed, [name]);
}

#[test]
fn the_default_retention_must_be_compliance_for_the_retention() {
    let cases = [
        (None, Err(Shortfall::NotEnabled)),
        (
            Some(LockConfiguration::default()),
            Err(Shortfall::NotEnabled),
        ),
        (Some(lock(None, None, None)), Err(Shortfall::NoDefault)),
        (
            Some(lock(Some("COMPLIANCE"), None, None)),
            Err(Shortfall::NoDefault),
        ),
        (
            Some(lock(Some("GOVERNANCE"), Some(400), None)),
            Err(Shortfall::Mode("GOVERNANCE".into())),
        ),
        (
            Some(lock(Some("COMPLIANCE"), Some(30), None)),
            Err(Shortfall::Short {
                kept: 30,
                needed: 365,
            }),
        ),
        (Some(lock(Some("COMPLIANCE"), Some(365), None)), Ok(())),
        (Some(lock(Some("COMPLIANCE"), None, Some(1))), Ok(())),
    ];
    for (configuration, expected) in cases {
        assert_eq!(
            check_configuration(configuration.as_ref(), 365),
            expected,
            "{configuration:?}"
        );
    }
}

#[test]
fn the_probe_must_be_retained_in_compliance_mode_long_enough() {
    let needed = "2027-12-21T04:55:00Z".parse().unwrap();
    let early = retention("COMPLIANCE", "2027-12-21T04:54:59Z");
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
        (
            Some(retention("COMPLIANCE", "2027-12-21T04:55:00Z")),
            Ok(()),
        ),
    ];
    for (kept, expected) in cases {
        assert_eq!(check_retention(kept.as_ref(), needed), expected, "{kept:?}");
    }
}

#[tokio::test]
async fn a_bucket_that_does_not_keep_the_probe_is_refused() {
    let early = retention("COMPLIANCE", "2027-01-01T00:00:00Z");
    let cases = [
        Settings {
            lock: None,
            ..Settings::default()
        },
        Settings {
            versioning: Versioning::Off,
            ..Settings::default()
        },
        Settings {
            retention: None,
            ..Settings::default()
        },
        Settings {
            retention: Some(early),
            ..Settings::default()
        },
        Settings {
            versioning: Versioning::Suspended,
            ..Settings::default()
        },
        Settings {
            delete_version: DeleteAnswer::Allow,
            ..Settings::default()
        },
        Settings {
            hide_markers: true,
            ..Settings::default()
        },
    ];
    let mut refused = Vec::new();
    for settings in cases {
        let (store, _) = FakeVersionedBucket::store(settings);
        refused.push(verify(&store, 365, now()).await.unwrap_err());
    }

    assert!(matches!(
        refused[0],
        LockError::Shortfall(Shortfall::NotEnabled)
    ));
    assert!(matches!(refused[1], LockError::NotVersioned));
    assert!(matches!(
        refused[2],
        LockError::Shortfall(Shortfall::NoRetention)
    ));
    assert!(matches!(
        refused[3],
        LockError::Shortfall(Shortfall::Expires { .. })
    ));
    assert!(matches!(refused[4], LockError::Unlocked("overwritten")));
    assert!(matches!(refused[5], LockError::Unlocked("deleted")));
    assert!(matches!(refused[6], LockError::Unpinned));
    let message = refused[0].to_string();
    assert!(message.contains("COMPLIANCE mode"), "{message}");
}

#[tokio::test]
async fn a_failed_request_proves_nothing() {
    let cases = [
        Settings {
            overwrite_fails: true,
            ..Settings::default()
        },
        Settings {
            delete_version: DeleteAnswer::Fail,
            ..Settings::default()
        },
    ];
    for settings in cases {
        let (store, _) = FakeVersionedBucket::store(settings);
        let refused = verify(&store, 365, now()).await.unwrap_err();
        assert!(matches!(refused, LockError::Inconclusive(_)), "{refused}");
    }
    let plain = TrailStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let unversioned = verify(&plain, 365, now()).await.unwrap_err();
    assert!(matches!(unversioned, LockError::NotVersioned));
}
