use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use object_store::memory::InMemory;
use object_store::{ObjectStoreExt, WriteMultipart};
use push_blob::memory::MemoryBlobStore;

use super::*;

#[tokio::test]
async fn the_gauge_keeps_the_most_bytes_that_were_read_and_not_yet_taken() {
    let gauge = Gauge::new();
    let store = ProbedStore::new(Arc::new(InMemory::new()), gauge.clone());
    let path = Path::from("a/b");
    store
        .put(&path, PutPayload::from(vec![1u8; 10]))
        .await
        .unwrap();
    store.copy(&path, &Path::from("a/c")).await.unwrap();

    let read = store.get(&path).await.unwrap();
    let parts: Vec<Bytes> = read.into_stream().try_collect().await.unwrap();
    let upload = store.put_multipart(&Path::from("a/d")).await.unwrap();
    let mut upload = WriteMultipart::new(upload);
    upload.write(&[2u8; 4]);
    upload.finish().await.unwrap();

    assert_eq!(parts.concat().len(), 10);
    assert_eq!((gauge.total(), gauge.peak()), (10, 10));
    let listed: Vec<_> = store.list(None).try_collect().await.unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(
        store
            .list_with_delimiter(None)
            .await
            .unwrap()
            .common_prefixes
            .len(),
        1
    );
    store.delete(&path).await.unwrap();
    assert_eq!(store.to_string(), "ProbedStore");
}

#[tokio::test]
async fn only_a_whole_object_read_of_an_attachment_store_is_counted() {
    let gauge = Gauge::new();
    let blobs = ProbedBlobs::new(Arc::new(MemoryBlobStore::default()), gauge.clone());
    let id = AttachmentId(uuid::Uuid::from_u128(1));
    let body: ByteStream = Box::pin(stream::once(async { Ok(Bytes::from_static(b"12345678")) }));
    blobs.put(id, body, 8).await.unwrap();

    let part = blobs.get(id, Some(0..4)).await.unwrap().unwrap();
    let _: Vec<Bytes> = part.body.try_collect().await.unwrap();
    assert_eq!(gauge.total(), 0);
    let whole = blobs.get(id, None).await.unwrap().unwrap();
    let _: Vec<Bytes> = whole.body.try_collect().await.unwrap();

    assert_eq!(gauge.total(), 8);
    assert!(
        blobs
            .get(AttachmentId(uuid::Uuid::nil()), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(blobs.list(Utc::now(), None).await.unwrap().ids.len() <= 1);
    blobs.delete(id).await.unwrap();
}
