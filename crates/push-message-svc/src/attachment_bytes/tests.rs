use super::*;
use futures_util::stream;
use push_blob::{keys::LocalKeyWrapper, memory::MemoryBlobStore};
use push_domain::{InMemoryStore, Quota, Store, Tx, UserId};

fn input(bytes: &[u8]) -> ByteStream {
    let bytes = bytes.to_vec();
    Box::pin(stream::once(async move { Ok(bytes.into()) }))
}

async fn setup() -> (InMemoryStore, Attachment) {
    let metadata = InMemoryStore::default();
    let uploader = UserId::new();
    let mut tx = metadata.begin().await.unwrap();
    tx.insert_user(uploader).await.unwrap();
    tx.commit().await.unwrap();
    let attachment = Attachment {
        id: AttachmentId::new(),
        uploader,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/png".into(),
        size: 3,
        width: 1,
        height: 1,
        sha256: Sha256::digest(b"abc").to_vec(),
        thumbnail: vec![],
        created_at: Utc::now(),
        claimed_at: None,
        file: push_domain::FileMeta::default(),
    };
    (metadata, attachment)
}

#[tokio::test]
async fn migrate_encrypt_resumes_verifies_and_rewrap_never_touches_objects() {
    let (metadata, attachment) = setup().await;
    metadata.reserve_blob(attachment.id).await.unwrap();
    BlobStore::put(&metadata, attachment.id, input(b"abc"), 3)
        .await
        .unwrap();
    AttachmentStore::put(
        &metadata,
        attachment.clone(),
        BlobRecord::postgres(attachment.id),
        &Quota::default(),
        3,
        Utc::now(),
    )
    .await
    .unwrap();
    let postgres = Arc::new(MemoryBlobStore::default());
    postgres.put(attachment.id, input(b"abc"), 3).await.unwrap();
    let object = Arc::new(MemoryBlobStore::default());
    let old = Arc::new(LocalKeyWrapper::from_keys([1; 32], None));
    let bytes = AttachmentBytes::new(
        postgres.clone(),
        Some(object.clone()),
        Some(old),
        2,
        true,
        true,
    )
    .unwrap();
    assert!(
        bytes
            .read(
                attachment.id,
                &metadata.blob_record(attachment.id).await.unwrap().unwrap()
            )
            .await
            .unwrap()
            .is_some()
    );
    assert!(bytes.migrate_one(&metadata, &attachment).await.unwrap());
    assert!(!bytes.migrate_one(&metadata, &attachment).await.unwrap());
    assert!(
        BlobStore::get(&metadata, attachment.id, None)
            .await
            .unwrap()
            .is_none()
    );
    let before = metadata.blob_record(attachment.id).await.unwrap().unwrap();
    let old_objects = object
        .list(Utc::now() + TimeDelta::hours(1), None)
        .await
        .unwrap();
    let current = Arc::new(LocalKeyWrapper::from_keys([2; 32], Some([1; 32])));
    let bytes = AttachmentBytes::new(
        postgres,
        Some(object.clone()),
        Some(current),
        2,
        false,
        false,
    )
    .unwrap();
    assert!(bytes.rewrap_one(&metadata, attachment.id).await.unwrap());
    assert!(!bytes.rewrap_one(&metadata, attachment.id).await.unwrap());
    let after = metadata.blob_record(attachment.id).await.unwrap().unwrap();
    assert_eq!(before.object_id, after.object_id);
    assert_ne!(before.envelope, after.envelope);
    assert_eq!(
        object
            .list(Utc::now() + TimeDelta::hours(1), None)
            .await
            .unwrap(),
        old_objects
    );
    bytes.verify(&attachment, &after).await.unwrap();
}

#[tokio::test]
async fn failed_verification_never_switches_and_legacy_requires_opt_in() {
    let (metadata, attachment) = setup().await;
    metadata.reserve_blob(attachment.id).await.unwrap();
    BlobStore::put(&metadata, attachment.id, input(b"abc"), 3)
        .await
        .unwrap();
    AttachmentStore::put(
        &metadata,
        attachment.clone(),
        BlobRecord::postgres(attachment.id),
        &Quota::default(),
        3,
        Utc::now(),
    )
    .await
    .unwrap();
    let postgres = Arc::new(MemoryBlobStore::default());
    postgres.put(attachment.id, input(b"bad"), 3).await.unwrap();
    let keys = Arc::new(LocalKeyWrapper::from_keys([1; 32], None));
    let bytes = AttachmentBytes::new(
        postgres,
        Some(Arc::new(MemoryBlobStore::default())),
        Some(keys),
        2,
        false,
        true,
    )
    .unwrap();
    let old = metadata.blob_record(attachment.id).await.unwrap().unwrap();
    assert!(bytes.read(attachment.id, &old).await.is_err());
    assert!(bytes.migrate_one(&metadata, &attachment).await.is_err());
    assert_eq!(
        metadata.blob_record(attachment.id).await.unwrap(),
        Some(old)
    );
    let mut read = BlobStore::get(&metadata, attachment.id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.body.next().await.unwrap().unwrap().as_ref(), b"abc");
}

#[tokio::test]
async fn metadata_delete_removes_envelope_then_drain_removes_object() {
    let (metadata, attachment) = setup().await;
    let raw = Arc::new(MemoryBlobStore::default());
    let keys = Arc::new(LocalKeyWrapper::from_keys([1; 32], None));
    let bytes = AttachmentBytes::new(
        Arc::new(MemoryBlobStore::default()),
        Some(raw.clone()),
        Some(keys),
        2,
        false,
        false,
    )
    .unwrap();
    let mut second = attachment.clone();
    second.id = AttachmentId::new();
    for attachment in [&attachment, &second] {
        let record = bytes.put(attachment, input(b"abc")).await.unwrap();
        metadata.reserve_blob(attachment.id).await.unwrap();
        AttachmentStore::put(
            &metadata,
            attachment.clone(),
            record,
            &Quota::default(),
            3,
            Utc::now(),
        )
        .await
        .unwrap();
        AttachmentStore::delete(&metadata, attachment.id)
            .await
            .unwrap();
    }
    assert!(metadata.blob_record(attachment.id).await.unwrap().is_none());
    assert!(raw.get(attachment.id, None).await.unwrap().is_some());
    let deleted_before = DELETED.load(Ordering::Relaxed);
    assert_eq!(bytes.drain(&metadata, Utc::now()).await.unwrap(), 2);
    assert_eq!(DELETED.load(Ordering::Relaxed) - deleted_before, 2);
    assert!(raw.get(attachment.id, None).await.unwrap().is_none());
    assert!(raw.get(second.id, None).await.unwrap().is_none());
}
