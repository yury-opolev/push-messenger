use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;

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
