use std::sync::Arc;

use futures_util::TryStreamExt;
use object_store::memory::InMemory;

use super::*;
use crate::sink::VersionedBucket;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

async fn collect(read: ObjectRead) -> Vec<u8> {
    let parts: Vec<Bytes> = read.body.try_collect().await.unwrap();
    parts.concat()
}

#[tokio::test]
async fn an_object_is_read_in_whole_or_in_part_and_a_missing_one_is_none() {
    let store = TrailStore::new(Arc::new(InMemory::new()));
    store.create("a/b", b"0123456789".to_vec()).await.unwrap();

    let whole = store.open_range("a/b", None).await.unwrap().unwrap();
    let part = store
        .open_range("a/b", Some(GetRange::Bounded(2..5)))
        .await
        .unwrap()
        .unwrap();
    let tail = store
        .open_range("a/b", Some(GetRange::Offset(7)))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(whole.total, 10);
    assert_eq!(part.total, 10);
    assert_eq!(collect(whole).await, b"0123456789");
    assert_eq!(collect(part).await, b"234");
    assert_eq!(collect(tail).await, b"789");
    assert!(store.open_range("a/c", None).await.unwrap().is_none());
    assert!(store.exists("a/b").await.unwrap());
    assert!(!store.exists("a/c").await.unwrap());
}

#[tokio::test]
async fn a_store_that_keeps_versions_reads_the_only_version_and_pins_it() {
    let (store, fake) = FakeVersionedBucket::store(Settings::default());
    store.create("a/b", b"one".to_vec()).await.unwrap();
    let attempt = store.attempt();

    let read = attempt.open_range("a/b", None).await.unwrap().unwrap();

    assert_eq!(collect(read).await, b"one");
    assert_eq!(attempt.pins_held(), 1);
    assert!(attempt.exists("a/b").await.unwrap());
    assert!(!attempt.exists("a/c").await.unwrap());
    fake.replace("a/b", b"two".to_vec()).await.unwrap();
    let shadowed = attempt.open_range("a/b", None).await.err().unwrap();
    assert!(matches!(shadowed, SinkError::Shadowed(_)), "{shadowed}");
    let exists = attempt.exists("a/b").await.unwrap_err();
    assert!(matches!(exists, SinkError::Shadowed(_)), "{exists}");
}
