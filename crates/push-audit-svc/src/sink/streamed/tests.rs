use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

#[tokio::test]
async fn a_streamed_object_is_whole_only_after_it_finishes() {
    let store = TrailStore::new(Arc::new(InMemory::new()));
    let mut object = store
        .create_streamed("exports/a/records.jsonl")
        .await
        .unwrap();

    object.write(b"one\n").await.unwrap();
    object.write(b"two\n").await.unwrap();
    assert!(
        store
            .read("exports/a/records.jsonl")
            .await
            .unwrap()
            .is_none()
    );
    object.finish().await.unwrap();

    let read = store
        .read("exports/a/records.jsonl")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.as_ref(), b"one\ntwo\n");
}

#[tokio::test]
async fn an_empty_streamed_object_is_created_and_an_aborted_one_is_not() {
    let store = TrailStore::new(Arc::new(InMemory::new()));

    let empty = store.create_streamed("exports/a/empty").await.unwrap();
    empty.finish().await.unwrap();
    let mut gone = store.create_streamed("exports/a/gone").await.unwrap();
    gone.write(b"partial").await.unwrap();
    gone.abort().await;

    assert_eq!(
        store.read("exports/a/empty").await.unwrap().unwrap().len(),
        0
    );
    assert!(store.read("exports/a/gone").await.unwrap().is_none());
}

#[tokio::test]
async fn a_streamed_object_syncs_a_local_file() {
    let directory = tempfile::tempdir().unwrap();
    let url = url::Url::from_directory_path(directory.path()).unwrap();
    let store = crate::sink::open(url.as_str(), &crate::sink::S3Options::default())
        .await
        .unwrap();
    let mut object = store.create_streamed("a/records.jsonl").await.unwrap();

    object.write(b"line\n").await.unwrap();
    object.finish().await.unwrap();

    let path = directory.path().join("a/records.jsonl");
    assert_eq!(std::fs::read(path).unwrap(), b"line\n");
}

#[tokio::test]
async fn a_streamed_object_is_pinned_and_held_as_a_plain_one_is() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    let attempt = store.holding_new().attempt();
    let mut object = attempt.create_streamed("exports/a/file").await.unwrap();

    object.write(b"bytes").await.unwrap();
    object.finish().await.unwrap();

    assert_eq!(attempt.pins_held(), 1);
    assert_eq!(
        fake.held_versions(),
        [("exports/a/file".to_string(), "1".to_string())]
    );
    assert_eq!(
        attempt
            .read("exports/a/file")
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"bytes"
    );
}

#[tokio::test]
async fn an_aborted_stream_in_a_bucket_that_keeps_versions_leaves_nothing() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    let store = store.holding_new();
    let mut object = store.create_streamed("exports/a/file").await.unwrap();

    object.write(b"partial").await.unwrap();
    object.abort().await;

    assert!(store.read("exports/a/file").await.unwrap().is_none());
    assert!(fake.held_versions().is_empty());
}
