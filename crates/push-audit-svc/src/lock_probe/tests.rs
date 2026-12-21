//! Which archives push-audit verifies, and which it refuses.

use super::*;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

fn now() -> Timestamp {
    "2026-12-21T05:00:00Z".parse().unwrap()
}

#[test]
fn s3_and_azure_are_verified_gcs_fails_closed_and_local_files_need_the_override() {
    for (url, backend) in [
        ("s3://bucket/trail", Backend::S3),
        (
            "https://account.blob.core.windows.net/trail",
            Backend::Azure,
        ),
    ] {
        assert_eq!(check(url, false).unwrap(), backend);
    }
    let gcs = check("gs://bucket/trail", true).unwrap_err();
    assert!(matches!(gcs, LockError::GcsNotImplemented));
    assert!(
        gcs.to_string().contains("GCS sink not implemented yet"),
        "{gcs}"
    );
    assert_eq!(Backend::Gcs.provider(), None);
    let names = [Backend::Files, Backend::S3, Backend::Azure, Backend::Gcs].map(Backend::name);
    assert_eq!(names, ["file", "s3", "azure", "gcs"]);
    assert_eq!(check("file:///trail", true).unwrap(), Backend::Files);
    assert!(matches!(
        check("file:///trail", false),
        Err(LockError::NotLockable)
    ));
    assert!(matches!(
        check("ftp://host/trail", true),
        Err(LockError::Unknown)
    ));
    assert!(matches!(check("not a url", true), Err(LockError::Unknown)));
    assert_eq!(Backend::Files.provider(), None);
}

#[tokio::test]
async fn each_cloud_archive_is_probed_and_local_files_are_not() {
    let demand = Demand {
        unlocked_override: true,
        days: 365,
        now: now(),
        legal_hold: false,
    };
    for (url, settings, backend) in [
        ("s3://bucket/trail", Settings::default(), Backend::S3),
        (
            "https://account.blob.core.windows.net/trail",
            Settings::azure(),
            Backend::Azure,
        ),
    ] {
        let (archive, _) = FakeVersionedBucket::store(settings);
        let (verified, probe) = verify(&archive, url, demand).await.unwrap();
        assert_eq!(verified, backend);
        assert!(
            probe
                .unwrap()
                .starts_with("lock-probe/20261221T050000.000000Z-")
        );
    }

    let files = TrailStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let unverified = verify(&files, "file:///trail", demand).await.unwrap();
    assert_eq!(unverified, (Backend::Files, None));
    let unversioned = verify(&files, "s3://bucket/trail", demand).await;
    assert!(matches!(
        unversioned,
        Err(LockError::NotVersioned(Provider::S3))
    ));
    let gcs = verify(&files, "gs://bucket/trail", demand).await;
    assert!(matches!(gcs, Err(LockError::GcsNotImplemented)));
}

#[test]
fn the_lock_keeps_records_for_the_longer_retention() {
    let retention = |days, deleted_account_days| push_audit::Retention {
        days,
        deleted_account_days,
        legal_hold: false,
    };

    assert_eq!(lock_days(&retention(Some(365), Some(730))), 730);
    assert_eq!(lock_days(&retention(Some(400), Some(30))), 400);
    assert_eq!(lock_days(&retention(None, None)), 0);
}
