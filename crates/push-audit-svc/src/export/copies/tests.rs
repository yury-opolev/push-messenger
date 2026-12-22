use std::sync::Arc;

use object_store::memory::InMemory;
use push_audit::Hash;
use push_audit::record::chat::AttachmentKind;

use super::*;
use crate::attachments::copy_one;
use crate::attachments::tests::{World, world};
use crate::erasure::{DataKeys, MemoryKeys, Month};

fn entry(world: &World) -> AttachmentEntry {
    AttachmentEntry {
        record_id: Uuid::from_u128(1),
        attachment_id: world.row.attachment_id,
        name: "plan.pdf".into(),
        kind: AttachmentKind::File,
        content_type: "application/pdf".into(),
        size: 47,
        sha256: Some(world.row.sha256),
        object: Some(world.row.object_name()),
        copy: None,
    }
}

fn archive() -> TrailStore {
    TrailStore::new(Arc::new(InMemory::new()))
}

#[tokio::test]
async fn a_copy_is_added_to_the_package_once_and_checked() {
    let world = world().await;
    let archive = archive();
    let keys = CopyKeys::new(world.trail.clone(), None);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let mut copies = Copies::new(archive, keys);

    let (first, file) = copies.attach(entry(&world)).await;
    let (second, again) = copies.attach(entry(&world)).await;

    assert_eq!(
        (first.copy, second.copy),
        (Some("included"), Some("included"))
    );
    let (name, bytes) = file.unwrap();
    assert_eq!(name, format!("attachments/{}", world.row.attachment_id));
    assert!(bytes.starts_with(b"the bytes of an attachment"));
    assert!(again.is_none());
}

#[tokio::test]
async fn a_copy_that_is_not_made_yet_is_pending_and_the_export_goes_on() {
    let world = world().await;
    let keys = CopyKeys::new(world.trail.clone(), None);
    let mut copies = Copies::new(archive(), keys);

    let (pending, file) = copies.attach(entry(&world)).await;

    assert_eq!(pending.copy, Some("copy_pending"));
    assert!(file.is_none());
}

#[tokio::test]
async fn a_shredded_or_corrupt_copy_is_named_and_an_attachment_without_a_copy_is_left_alone() {
    let world = world().await;
    let archive = archive();
    let data = Arc::new(MemoryKeys::new(world.trail.clone()));
    let keys = CopyKeys::new(world.trail.clone(), Some(data.clone()));
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let mut copies = Copies::new(archive, keys);
    let month: Month = "2026-12".parse().unwrap();
    data.destroy(
        world.row.subject,
        month,
        &"erasure_request".parse().unwrap(),
    )
    .await
    .unwrap();
    let corrupt = AttachmentEntry {
        sha256: Some(Hash([3; 32])),
        ..entry(&world)
    };
    let plain = AttachmentEntry {
        object: None,
        ..entry(&world)
    };

    let (shredded, _) = copies.attach(entry(&world)).await;
    let (unreadable, _) = copies.attach(corrupt).await;
    let (untouched, file) = copies.attach(plain).await;

    assert_eq!(shredded.copy, Some("unrecoverable"));
    assert_eq!(unreadable.copy, Some("unreadable"));
    assert_eq!((untouched.copy, file), (None, None));
}
