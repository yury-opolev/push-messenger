use bytes::Bytes;
use futures_util::stream;
use push_blob::memory::MemoryBlobStore;
use uuid::Uuid;

use super::*;

#[tokio::test]
async fn the_ranges_that_are_read_in_order_hash_as_the_object() {
    let tap = Tap::default();
    let tapped = Tapped::new(Arc::new(MemoryBlobStore::default()), tap.clone());
    let id = AttachmentId(Uuid::from_u128(1));
    let body: ByteStream = Box::pin(stream::once(async {
        Ok(Bytes::from_static(b"headerbody"))
    }));
    tapped.put(id, body, 10).await.unwrap();

    for range in [0..6, 6..10] {
        let read = tapped.get(id, Some(range)).await.unwrap().unwrap();
        let _: Vec<Bytes> = read.body.try_collect().await.unwrap();
    }

    let hash: [u8; 32] = tap.lock().unwrap().clone().finalize().into();
    assert_eq!(hash, <[u8; 32]>::from(Sha256::digest(b"headerbody")));
    assert!(
        tapped
            .get(AttachmentId(Uuid::nil()), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(tapped.list(Utc::now(), None).await.is_ok());
    tapped.delete(id).await.unwrap();
}
