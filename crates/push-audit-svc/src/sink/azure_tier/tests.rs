//! The tier requests against a local server that answers as the Blob service does, and the
//! availability of archived objects in the fake bucket.

use super::*;
use crate::sink::azure_container::tests::{container, seen};
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

#[tokio::test]
async fn an_archived_version_is_asked_back_to_cold_with_the_standard_priority() {
    let (container, server) = container(vec![(202, vec![], "")]).await;

    container.rehydrate("days/0/a", "v1").await.unwrap();

    assert_eq!(
        seen(&server),
        ["PUT /trail/arch%20ive%2Bx/days/0/a?comp=tier&versionid=v1"]
    );
    let requests = server.seen.lock().unwrap();
    assert_eq!(requests[0].1["x-ms-access-tier"], "Cold");
    assert_eq!(requests[0].1["x-ms-rehydrate-priority"], "Standard");
    assert_eq!(requests[0].1["authorization"], "Bearer entra-token");
}

#[tokio::test]
async fn a_refused_tier_change_names_the_status_and_the_code_and_nothing_else() {
    let denied = (
        403,
        vec![("x-ms-error-code", "AuthorizationPermissionMismatch")],
        "",
    );
    let (container, _server) = container(vec![denied]).await;

    let error = container.rehydrate("days/0/a", "v1").await.unwrap_err();

    let text = error.to_string();
    assert!(text.contains("403") && text.contains("AuthorizationPermissionMismatch"));
    assert!(!text.contains("entra-token") && !text.contains("127.0.0.1"));
}

#[tokio::test]
async fn an_archived_object_is_asked_back_once_and_then_pends() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    store.create("days/0/a", b"one".to_vec()).await.unwrap();
    store.create("days/0/b", b"two".to_vec()).await.unwrap();
    fake.set_tier("days/0/a", Tier::Archive);

    let first = store.availability("days/0/a").await.unwrap();
    let second = store.availability("days/0/a").await.unwrap();
    let online = store.availability("days/0/b").await.unwrap();
    let absent = store.availability("days/0/none").await.unwrap();

    assert_eq!(
        (first, second, online, absent),
        (
            Availability::Requested,
            Availability::Pending,
            Availability::Readable,
            Availability::Readable
        )
    );
    assert_eq!(fake.rehydrations().len(), 1);
}

#[tokio::test]
async fn a_store_without_tiers_always_reads_and_lists_no_tiers() {
    let (s3, _) = FakeVersionedBucket::store(Settings::default());
    s3.create("days/0/a", b"one".to_vec()).await.unwrap();
    let plain = TrailStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));

    assert_eq!(
        s3.availability("days/0/a").await.unwrap(),
        Availability::Readable
    );
    assert_eq!(
        plain.availability("x").await.unwrap(),
        Availability::Readable
    );
    assert!(plain.tiered("days").await.unwrap().is_empty());
}

#[tokio::test]
async fn the_tiers_of_a_prefix_list_each_version_but_no_delete_marker() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    store.create("days/0/a", b"one".to_vec()).await.unwrap();
    store.create("days/0/b", b"two".to_vec()).await.unwrap();
    store.create("other/c", b"three".to_vec()).await.unwrap();
    fake.set_tier("days/0/b", Tier::Cool);

    let tiers: Vec<_> = store
        .tiered("days")
        .await
        .unwrap()
        .into_iter()
        .map(|version| (version.name, version.tier))
        .collect();

    assert_eq!(
        tiers,
        [
            ("days/0/a".to_string(), Some(Tier::Hot)),
            ("days/0/b".to_string(), Some(Tier::Cool))
        ]
    );
}
