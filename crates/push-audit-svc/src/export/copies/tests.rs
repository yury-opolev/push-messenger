use std::collections::BTreeSet;
use std::sync::Arc;

use object_store::memory::InMemory;
use push_audit::Hash;
use push_audit::record::chat::AttachmentKind;

use super::*;
use crate::attachments::copy_one;
use crate::attachments::tests::streaming::{BOUND, large, probed_files};
use crate::attachments::tests::{World, world};
use crate::erasure::{DataKeys, MemoryKeys, Month};
use crate::export::package::{PackageWriter, StorePackage};
use crate::sink::probe::Gauge;

const EXPORT: u128 = 9;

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

/// A package in a store in memory, and the store.
fn package() -> (TrailStore, StorePackage) {
    let store = archive();
    (
        store.clone(),
        StorePackage::new(store, Uuid::from_u128(EXPORT)),
    )
}

fn file_name(attachment: Uuid) -> String {
    format!("{}/attachments/{attachment}", Uuid::from_u128(EXPORT))
}

#[tokio::test]
async fn a_copy_is_streamed_into_the_package_once_and_checked() {
    let world = world().await;
    let archive = archive();
    let keys = CopyKeys::new(world.trail.clone(), None);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let mut copies = Copies::new(archive, keys);
    let (store, target) = package();
    let mut writer = PackageWriter::new(&target);

    let first = copies.attach(entry(&world), &mut writer).await.unwrap();
    let second = copies.attach(entry(&world), &mut writer).await.unwrap();

    assert_eq!(
        (first.copy, second.copy),
        (Some("included"), Some("included"))
    );
    let name = file_name(world.row.attachment_id);
    let bytes = store.read(&name).await.unwrap().unwrap();
    assert!(bytes.starts_with(b"the bytes of an attachment"));
    assert_eq!(writer.files().len(), 1);
}

#[tokio::test]
async fn a_copy_that_is_not_made_yet_is_pending_and_the_export_goes_on() {
    let world = world().await;
    let keys = CopyKeys::new(world.trail.clone(), None);
    let mut copies = Copies::new(archive(), keys);
    let (_, target) = package();
    let mut writer = PackageWriter::new(&target);

    let pending = copies.attach(entry(&world), &mut writer).await.unwrap();

    assert_eq!(pending.copy, Some("copy_pending"));
    assert!(writer.files().is_empty());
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
        &BTreeSet::new(),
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
    let (_, target) = package();
    let mut writer = PackageWriter::new(&target);

    let shredded = copies.attach(entry(&world), &mut writer).await.unwrap();
    let unreadable = copies.attach(corrupt, &mut writer).await.unwrap();
    let untouched = copies.attach(plain, &mut writer).await.unwrap();

    assert_eq!(shredded.copy, Some("unrecoverable"));
    assert_eq!(unreadable.copy, Some("unreadable"));
    assert_eq!(untouched.copy, None);
    assert!(writer.files().is_empty());
}

#[tokio::test]
async fn bytes_that_fail_on_the_way_are_not_kept_and_the_copy_is_unreadable() {
    let world = world().await;
    let archive = archive();
    let keys = CopyKeys::new(world.trail.clone(), None);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let name = world.row.object_name();
    let mut stored = archive.read(&name).await.unwrap().unwrap().to_vec();
    let last = stored.len() - 1;
    stored[last] ^= 1;
    archive.delete(&name).await.unwrap();
    archive.create(&name, stored).await.unwrap();
    let mut copies = Copies::new(archive, keys);
    let (store, target) = package();
    let mut writer = PackageWriter::new(&target);

    let attached = copies.attach(entry(&world), &mut writer).await.unwrap();

    assert_eq!(attached.copy, Some("unreadable"));
    assert!(writer.files().is_empty());
    assert!(store.list("").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_large_copy_is_decrypted_and_verified_into_the_package_with_bounded_memory() {
    let large = large(64).await;
    let source_files = tempfile::tempdir().unwrap();
    let keys = CopyKeys::new(large.trail.clone(), None);
    let writing = probed_files(&source_files, &Gauge::new());
    copy_one(&large.source, &writing, &keys, &large.row)
        .await
        .unwrap();
    let gauge = Gauge::new();
    let output = tempfile::tempdir().unwrap();
    let target = StorePackage::new(probed_files(&output, &gauge), Uuid::from_u128(EXPORT));
    let mut writer = PackageWriter::new(&target);
    let mut copies = Copies::new(probed_files(&source_files, &gauge), keys);
    let large_entry = AttachmentEntry {
        record_id: Uuid::from_u128(1),
        attachment_id: large.row.attachment_id,
        name: "video.mp4".into(),
        kind: AttachmentKind::File,
        content_type: "video/mp4".into(),
        size: 64 << 20,
        sha256: Some(large.row.sha256),
        object: Some(large.row.object_name()),
        copy: None,
    };

    let attached = copies.attach(large_entry, &mut writer).await.unwrap();

    assert_eq!(attached.copy, Some("included"));
    let path = output.path().join(file_name(large.row.attachment_id));
    assert_eq!(std::fs::metadata(path).unwrap().len(), 64 << 20);
    let listed = writer.files();
    let hash: String = large
        .row
        .sha256
        .0
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(listed.values().collect::<Vec<_>>(), [&hash]);
    assert!(gauge.total() > 64 << 20, "{}", gauge.total());
    assert!(gauge.peak() < BOUND, "{}", gauge.peak());
}
