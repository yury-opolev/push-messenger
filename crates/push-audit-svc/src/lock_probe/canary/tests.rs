//! The lock check against `FakeVersionedBucket`, answering as S3 or Azure. These tests
//! show what push-audit does with each answer of a bucket. They prove nothing about any
//! provider's WORM storage.

use crate::sink::bucket::Retention;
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

    let name = verify(&store, Provider::S3, 365, now()).await.unwrap();

    assert!(
        name.starts_with("lock-probe/20261221T050000.000000Z-"),
        "{name}"
    );
    assert!(matches!(store.read(&name).await, Err(SinkError::Hidden(_))));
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
        let settings = LockSettings::ObjectLock(configuration);
        assert_eq!(check_settings(&settings, 365), expected, "{settings:?}");
    }
}

#[tokio::test]
async fn a_bucket_that_does_not_keep_the_probe_is_refused() {
    let early = retention("COMPLIANCE", "2027-01-01T00:00:00Z");
    let cases = [
        Settings {
            lock: LockSettings::ObjectLock(None),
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
        refused.push(verify(&store, Provider::S3, 365, now()).await.unwrap_err());
    }

    assert!(matches!(
        refused[0],
        LockError::Shortfall(Shortfall::NotEnabled, Provider::S3)
    ));
    assert!(matches!(refused[1], LockError::NotVersioned(Provider::S3)));
    assert!(matches!(
        refused[2],
        LockError::Shortfall(Shortfall::NoRetention, _)
    ));
    assert!(matches!(
        refused[3],
        LockError::Shortfall(Shortfall::Expires { .. }, _)
    ));
    assert!(matches!(refused[4], LockError::Unlocked("overwritten")));
    assert!(matches!(refused[5], LockError::Unlocked("deleted")));
    assert!(matches!(refused[6], LockError::Unpinned));
    let message = refused[0].to_string();
    assert!(message.contains("COMPLIANCE mode"), "{message}");
    assert!(
        refused[1].to_string().contains("S3 Object Lock"),
        "{}",
        refused[1]
    );
}

#[tokio::test]
async fn a_failed_request_proves_nothing() {
    let cases = [
        Settings {
            replace: DeleteAnswer::Fail,
            ..Settings::default()
        },
        Settings {
            delete_current: DeleteAnswer::Fail,
            ..Settings::default()
        },
        Settings {
            delete_version: DeleteAnswer::Fail,
            ..Settings::default()
        },
    ];
    for settings in cases {
        let (store, _) = FakeVersionedBucket::store(settings);
        let refused = verify(&store, Provider::S3, 365, now()).await.unwrap_err();
        assert!(matches!(refused, LockError::Inconclusive(_)), "{refused}");
    }
    let plain = TrailStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let unversioned = verify(&plain, Provider::Azure, 365, now())
        .await
        .unwrap_err();
    assert!(matches!(
        unversioned,
        LockError::NotVersioned(Provider::Azure)
    ));
    assert!(
        unversioned
            .to_string()
            .contains("version-level immutability")
    );
}

#[tokio::test]
async fn an_azure_container_that_keeps_versions_and_refuses_deletes_passes() {
    let (store, _) = FakeVersionedBucket::store(Settings::azure());

    let name = verify(&store, Provider::Azure, 365, now()).await.unwrap();

    let shadowed = store.read(&name).await.unwrap_err();
    assert!(matches!(shadowed, SinkError::Shadowed(_)), "{shadowed}");
}

#[tokio::test]
async fn an_azure_container_that_accepts_a_plain_delete_is_unlocked() {
    let accepting = Settings {
        delete_current: DeleteAnswer::Allow,
        ..Settings::azure()
    };
    let (store, _) = FakeVersionedBucket::store(accepting);

    let refused = verify(&store, Provider::Azure, 365, now())
        .await
        .unwrap_err();

    assert!(
        matches!(refused, LockError::Unlocked("deleted")),
        "{refused}"
    );
}

#[tokio::test]
async fn a_policy_that_is_not_locked_or_not_long_enough_is_refused() {
    let unlocked = retention("Unlocked", "2030-01-01T00:00:00Z");
    let cases = [
        Settings {
            retention: Some(unlocked),
            ..Settings::azure()
        },
        Settings {
            lock: LockSettings::VersionLevel(Some(false)),
            ..Settings::azure()
        },
    ];
    let mut refused = Vec::new();
    for settings in cases {
        let provider = settings.provider;
        let (store, _) = FakeVersionedBucket::store(settings);
        refused.push(verify(&store, provider, 365, now()).await.unwrap_err());
    }

    let messages: Vec<String> = refused.iter().map(ToString::to_string).collect();
    assert!(
        messages[0].contains("in Unlocked mode, not Locked"),
        "{}",
        messages[0]
    );
    assert!(messages[0].contains("lock its default"), "{}", messages[0]);
    assert!(
        messages[1].contains("version-level immutability"),
        "{}",
        messages[1]
    );
    assert!(messages[1].contains("#the-storage-lock"), "{}", messages[1]);
}

#[test]
fn an_azure_container_must_not_deny_version_level_immutability() {
    let cases = [
        (LockSettings::VersionLevel(None), Ok(())),
        (LockSettings::VersionLevel(Some(true)), Ok(())),
        (
            LockSettings::VersionLevel(Some(false)),
            Err(Shortfall::NotVersionLevel),
        ),
    ];
    for (settings, expected) in cases {
        assert_eq!(check_settings(&settings, 365), expected, "{settings:?}");
    }
}

#[tokio::test]
async fn an_azure_archive_keeps_a_hold_on_the_probe() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    let name = verify(&store, Provider::Azure, 365, now()).await.unwrap();

    legal_hold(&store, &name).await.unwrap();

    assert!(
        fake.held_versions().is_empty(),
        "the probe is released again"
    );
}

#[tokio::test]
async fn an_archive_that_ignores_the_hold_or_cannot_hold_fails_the_probe() {
    let ignoring = Settings {
        ignore_holds: true,
        ..Settings::azure()
    };
    let (store, _) = FakeVersionedBucket::store(ignoring);
    let name = verify(&store, Provider::Azure, 365, now()).await.unwrap();
    let (s3, _) = FakeVersionedBucket::store(Settings::default());
    let s3_name = verify(&s3, Provider::S3, 365, now()).await.unwrap();

    let ignored = legal_hold(&store, &name).await.unwrap_err();
    let unsupported = legal_hold(&s3, &s3_name).await.unwrap_err();

    assert!(matches!(ignored, LockError::HoldIgnored), "{ignored}");
    assert!(
        ignored
            .to_string()
            .contains("Storage Blob Data Contributor")
    );
    assert!(
        matches!(unsupported, LockError::NoLegalHold),
        "{unsupported}"
    );
}
