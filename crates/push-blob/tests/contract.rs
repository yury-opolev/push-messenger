use std::sync::Arc;

use bytes::Bytes;
use chrono::{Duration, Utc};
use futures_util::{StreamExt, stream};
use push_blob::{memory::MemoryBlobStore, provider::ObjectBlobStore};
use push_domain::{AttachmentId, BlobStore, ByteStream, DomainError};

fn body(data: &'static [u8]) -> ByteStream {
    Box::pin(stream::iter([Ok(Bytes::from_static(data))]))
}

async fn contract(store: Arc<dyn BlobStore>) {
    let id = AttachmentId::new();
    assert!(store.get(id, None).await.unwrap().is_none());
    assert_eq!(store.put(id, body(b"abcdef"), 6).await.unwrap(), 6);
    assert!(store.put(id, body(b"replacement"), 20).await.is_err());
    let read = store.get(id, Some(2..5)).await.unwrap().unwrap();
    assert_eq!((read.size, read.total_size), (3, 6));
    let data: Vec<_> = read.body.map(Result::unwrap).collect().await;
    assert_eq!(data.concat(), b"cde");
    for range in [6..7, std::ops::Range { start: 3, end: 2 }, 0..7] {
        assert!(store.get(id, Some(range)).await.is_err());
    }
    let read = store.get(id, Some(6..6)).await.unwrap().unwrap();
    assert_eq!(read.size, 0);
    assert_eq!(read.body.count().await, 0);
    let read = store.get(id, None).await.unwrap().unwrap();
    let data: Vec<_> = read.body.map(Result::unwrap).collect().await;
    assert_eq!(data.concat(), b"abcdef");
    let cutoff = Utc::now() + Duration::seconds(1);
    assert!(
        store
            .list(cutoff - Duration::days(1), None)
            .await
            .unwrap()
            .ids
            .is_empty()
    );
    assert!(store.list(cutoff, Some("bad cursor".into())).await.is_err());
    assert!(store.list(cutoff, None).await.unwrap().ids.contains(&id));
    store.delete(id).await.unwrap();
    store.delete(id).await.unwrap();
    assert!(store.get(id, None).await.unwrap().is_none());

    let id = AttachmentId::new();
    assert!(store.put(id, body(b"too long"), 2).await.is_err());
    assert!(store.get(id, None).await.unwrap().is_none());
    let failure = Box::pin(stream::iter([
        Ok(Bytes::from(vec![7; 6 * 1024 * 1024])),
        Err(DomainError::Store("sensitive source failure".into())),
    ]));
    let error = store.put(id, failure, 20 * 1024 * 1024).await.unwrap_err();
    assert!(!error.to_string().contains("sensitive"));
    assert!(store.get(id, None).await.unwrap().is_none());
    let pending = Box::pin(
        stream::once(async { Ok(Bytes::from(vec![0; 6 * 1024 * 1024])) }).chain(stream::pending()),
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            store.put(id, pending, 20 * 1024 * 1024)
        )
        .await
        .is_err()
    );
    assert!(store.get(id, None).await.unwrap().is_none());
    assert_eq!(store.put(id, body(b""), 0).await.unwrap(), 0);
    assert_eq!(store.get(id, None).await.unwrap().unwrap().total_size, 0);
    store.delete(id).await.unwrap();

    let id = AttachmentId::new();
    let data = Bytes::from(vec![42; 6 * 1024 * 1024]);
    let len = data.len() as u64;
    let input = Box::pin(stream::iter([Ok(data.clone())]));
    assert_eq!(store.put(id, input, len).await.unwrap(), len);
    let read = store
        .get(id, Some(5 * 1024 * 1024 - 1..5 * 1024 * 1024 + 1))
        .await
        .unwrap()
        .unwrap();
    let chunks: Vec<_> = read.body.map(Result::unwrap).collect().await;
    assert_eq!(chunks.concat(), [42, 42]);
    store.delete(id).await.unwrap();

    let id = AttachmentId::new();
    let (a, b) = tokio::join!(
        store.put(id, body(b"first"), 6),
        store.put(id, body(b"second"), 6),
    );
    assert_ne!(a.is_ok(), b.is_ok());
    store.delete(id).await.unwrap();
}

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .join(format!(".blob-contract-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn memory_contract() {
    contract(Arc::new(MemoryBlobStore::default())).await;
}

#[tokio::test]
async fn local_contract() {
    let root = Scratch::new();
    contract(Arc::new(ObjectBlobStore::local(&root.0).unwrap())).await;
}

async fn pagination(store: &dyn BlobStore) {
    let mut expected = Vec::new();
    for _ in 0..257 {
        let id = AttachmentId::new();
        store.put(id, body(b"page"), 4).await.unwrap();
        expected.push(id);
    }
    expected.sort();
    let young = store
        .list(Utc::now() - Duration::days(1), None)
        .await
        .unwrap();
    assert!(young.ids.is_empty());
    assert!(
        young.next.is_some(),
        "young objects must still consume the scan budget"
    );
    let cutoff = Utc::now() + Duration::seconds(1);
    let first = store.list(cutoff, None).await.unwrap();
    assert_eq!(first.ids.len(), 256);
    let retired_cursor = first.next.clone();
    let last = store.list(cutoff, first.next).await.unwrap();
    let mut actual = first.ids;
    actual.extend(last.ids);
    actual.sort();
    assert_eq!(actual, expected);
    assert!(last.next.is_none());
    let restarted = store.list(cutoff, retired_cursor).await.unwrap();
    assert_eq!(restarted.ids.len(), 256);
    assert!(restarted.next.is_some());
    for id in expected {
        store.delete(id).await.unwrap();
    }
}

#[tokio::test]
async fn paginated_orphan_scan_memory_and_local() {
    pagination(&MemoryBlobStore::default()).await;
    let root = Scratch::new();
    pagination(&ObjectBlobStore::local(&root.0).unwrap()).await;
}

#[tokio::test]
async fn cloud_listing_consumes_one_native_page_including_empty_filtered_pages() {
    use axum::{extract::State, http::Uri};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    async fn handler(State(calls): State<Arc<AtomicUsize>>, uri: Uri) -> String {
        calls.fetch_add(1, Ordering::SeqCst);
        let query = uri.query().unwrap();
        let fields: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(fields.get("max-keys").map(String::as_str), Some("256"));
        assert_eq!(
            fields.get("prefix").map(String::as_str),
            Some("tenant/attachments/v1/")
        );
        if query.contains("continuation-token=") {
            assert!(query.contains("continuation-token=next-page"));
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>tenant/attachments/v1/00000000-0000-4000-8000-000000000001</Key>\
             <LastModified>2024-01-01T00:00:00Z</LastModified>\
             <Size>1</Size><ETag>test</ETag></Contents></ListBucketResult>"
                .into()
        } else {
            format!(
                "<ListBucketResult><IsTruncated>true</IsTruncated>\
                 <NextContinuationToken>next-page</NextContinuationToken>\
                 <Contents><Key>tenant/attachments/v1/{}</Key>\
                 <LastModified>2026-01-01T00:00:00Z</LastModified>\
                 <Size>1</Size><ETag>test</ETag></Contents></ListBucketResult>",
                uuid::Uuid::new_v4()
            )
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(handler)
        .with_state(calls.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    struct Stop(tokio::task::JoinHandle<()>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _stop = Stop(server);
    // Build through the configured cloud path, rather than a test-only pager.
    let root = Scratch::new();
    std::fs::write(root.0.join("access"), "test").unwrap();
    std::fs::write(root.0.join("secret"), "test").unwrap();
    let store = push_blob::config::BlobConfig::DevelopmentS3 {
        bucket: "bucket".into(),
        region: "us-east-1".into(),
        endpoint,
        credentials: Some(push_blob::config::CredentialFiles {
            access_key: root.0.join("access"),
            secret_key: root.0.join("secret"),
            session_token: None,
        }),
    }
    .builder("tenant")
    .build()
    .await
    .unwrap();
    let first = store
        .list("2025-01-01T00:00:00Z".parse().unwrap(), None)
        .await
        .unwrap();
    assert!(first.ids.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(first.next.is_some());
    let last = store
        .list("2025-01-01T00:00:00Z".parse().unwrap(), first.next)
        .await
        .unwrap();
    assert!(last.next.is_none());
    assert_eq!(last.ids.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn staging_sweep_is_age_gated_bounded_and_ignores_foreign_names() {
    use object_store::{ObjectStoreExt, memory::InMemory, path::Path};
    use push_blob::provider::{PAGE_SIZE, STAGING_PREFIX};
    let backend = Arc::new(InMemory::new());
    let foreign = Path::from(format!("{STAGING_PREFIX}/not-a-uuid"));
    backend
        .put(&foreign, Bytes::from_static(b"foreign").into())
        .await
        .unwrap();
    let mut stale = Vec::new();
    for _ in 0..2 {
        let path = Path::from(format!("{STAGING_PREFIX}/{}", uuid::Uuid::new_v4()));
        backend
            .put(&path, Bytes::from_static(b"stale").into())
            .await
            .unwrap();
        stale.push(path);
    }
    let store = ObjectBlobStore::new(backend.clone());
    assert_eq!(
        store
            .cleanup_staging(Utc::now() - Duration::days(1), 1)
            .await
            .unwrap(),
        0
    );
    assert!(store.cleanup_staging(Utc::now(), 0).await.is_err());
    assert!(
        store
            .cleanup_staging(Utc::now(), PAGE_SIZE + 1)
            .await
            .is_err()
    );
    let before = Utc::now() + Duration::seconds(1);
    let mut deleted = 0;
    for _ in 0..8 {
        let count = store.cleanup_staging(before, 1).await.unwrap();
        assert!(count <= 1);
        deleted += count;
    }
    assert_eq!(deleted, 2);
    assert!(backend.head(&foreign).await.is_ok());
    for path in stale {
        assert!(backend.head(&path).await.is_err());
    }
}

#[tokio::test]
#[ignore = "requires a disposable loopback MinIO bucket and mounted credential files"]
async fn minio_contract() {
    use push_blob::config::{BlobConfig, CredentialFiles};
    let env = |name| std::env::var(name).expect(name);
    let store = BlobConfig::DevelopmentS3 {
        bucket: env("PUSH_BLOB_MINIO_BUCKET"),
        region: "us-east-1".into(),
        endpoint: env("PUSH_BLOB_MINIO_ENDPOINT"),
        credentials: Some(CredentialFiles {
            access_key: env("PUSH_BLOB_MINIO_ACCESS_KEY_FILE").into(),
            secret_key: env("PUSH_BLOB_MINIO_SECRET_KEY_FILE").into(),
            session_token: None,
        }),
    }
    .build()
    .await
    .unwrap();
    contract(Arc::new(store)).await;
}

#[tokio::test]
async fn the_object_store_is_shared_with_the_blob_store() {
    use object_store::ObjectStoreExt;

    let store = ObjectBlobStore::default();
    let path = object_store::path::Path::from("trail/object");
    store
        .object_store()
        .put(&path, Bytes::from_static(b"kept").into())
        .await
        .unwrap();

    let read = store.object_store().get(&path).await.unwrap();
    assert_eq!(read.bytes().await.unwrap().as_ref(), b"kept");
}
