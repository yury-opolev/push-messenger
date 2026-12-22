use std::sync::Arc;

use object_store::memory::InMemory;
use uuid::Uuid;

use super::*;
use crate::attachments::copy_one;
use crate::attachments::keys::CopyKeys;
use crate::attachments::tests::world;

#[tokio::test]
async fn a_copy_is_read_by_ranges_of_its_encrypted_bytes() {
    let world = world().await;
    let archive = TrailStore::new(Arc::new(InMemory::new()));
    let keys = CopyKeys::new(world.trail.clone(), None);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let name = world.row.object_name();
    let stored = archive.read(&name).await.unwrap().unwrap();

    let archived = Archived::open(&archive, &name).await.unwrap().unwrap();
    let id = AttachmentId(world.row.attachment_id);
    let whole = archived.get(id, None).await.unwrap().unwrap();
    let part = archived.get(id, Some(2..6)).await.unwrap().unwrap();

    assert_eq!(archived.header.attachment_id, world.row.attachment_id);
    let ciphertext = &stored[stored.len() - whole.total_size as usize..];
    let whole_bytes: Vec<Bytes> = whole.body.try_collect().await.unwrap();
    assert_eq!(whole_bytes.concat(), ciphertext);
    assert_eq!((part.size, part.total_size), (4, whole.total_size));
    let part_bytes: Vec<Bytes> = part.body.try_collect().await.unwrap();
    assert_eq!(part_bytes.concat(), &ciphertext[2..6]);
    assert!(Archived::open(&archive, "absent").await.unwrap().is_none());
}

#[tokio::test]
async fn a_copy_in_the_archive_is_read_only() {
    let world = world().await;
    let archive = TrailStore::new(Arc::new(InMemory::new()));
    let keys = CopyKeys::new(world.trail.clone(), None);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let archived = Archived::open(&archive, &world.row.object_name())
        .await
        .unwrap()
        .unwrap();
    let id = AttachmentId(Uuid::nil());
    let body: ByteStream = Box::pin(futures_util::stream::empty());

    assert!(archived.put(id, body, 1).await.is_err());
    assert!(archived.delete(id).await.is_err());
    assert!(archived.list(Utc::now(), None).await.is_err());
}
