//! Copies of large attachments, with the bytes in flight measured. The plain bytes are made
//! one megabyte at a time and the stores are local files, so no test holds a whole object.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use object_store::local::LocalFileSystem;
use push_blob::encryption::{DEFAULT_SEGMENT_BYTES, EncryptedBlobStore};
use push_blob::keys::LocalKeyWrapper;
use push_blob::provider::ObjectBlobStore;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::*;
use crate::sink::probe::{Gauge, ProbedBlobs, ProbedStore};

const MEGABYTE: usize = 1 << 20;

/// More than the bytes that a stream may keep in flight: a few parts of an upload and a segment.
pub(crate) const BOUND: u64 = 32 << 20;

/// A large encrypted attachment in a store of local files.
pub(crate) struct Large {
    pub source: AttachmentSource,
    pub row: CopyRow,
    pub trail: Arc<LocalKeyWrapper>,
    /// Counts what a whole-object read of the source hands out.
    pub gauge: Arc<Gauge>,
    _directory: TempDir,
}

pub(crate) async fn large(megabytes: u64) -> Large {
    let directory = tempfile::tempdir().unwrap();
    let blobs = Arc::new(ObjectBlobStore::local(directory.path()).unwrap());
    let encrypted =
        EncryptedBlobStore::new(blobs.clone(), attachment_keys(), DEFAULT_SEGMENT_BYTES).unwrap();
    let hasher = Arc::new(Mutex::new(Sha256::new()));
    let made = hasher.clone();
    let body = stream::iter(0..megabytes).map(move |index| {
        let chunk = vec![(index % 251) as u8; MEGABYTE];
        made.lock().unwrap().update(&chunk);
        Ok(Bytes::from(chunk))
    });
    let id = AttachmentId(Uuid::now_v7());
    let size = megabytes * MEGABYTE as u64;
    let envelope = encrypted.put(id, Box::pin(body), size, size).await.unwrap();
    let sha256 = Hash(hasher.lock().unwrap().clone().finalize().into());
    let gauge = Gauge::new();
    let probed = Arc::new(ProbedBlobs::new(blobs, gauge.clone()));
    let row = CopyRow {
        object_id: id.0,
        attachment_id: id.0,
        subject: Uuid::from_u128(5),
        day: DAY.parse().unwrap(),
        envelope: serde_json::to_string(&envelope).unwrap(),
        sha256,
        queued_at: "2026-12-20T10:00:00Z".parse().unwrap(),
        attempts: 0,
    };
    Large {
        source: AttachmentSource::new(probed, attachment_keys()),
        row,
        trail: Arc::new(LocalKeyWrapper::from_keys([2; 32], None)),
        gauge,
        _directory: directory,
    }
}

/// A store of local files in `directory` whose reads and uploads report to `gauge`.
pub(crate) fn probed_files(directory: &TempDir, gauge: &Arc<Gauge>) -> TrailStore {
    let files = LocalFileSystem::new_with_prefix(directory.path()).unwrap();
    let objects = Arc::new(ProbedStore::new(Arc::new(files), gauge.clone()));
    TrailStore::files(objects, directory.path().into())
}

#[tokio::test]
async fn copying_a_large_attachment_keeps_a_bounded_amount_in_flight() {
    let large = large(64).await;
    let directory = tempfile::tempdir().unwrap();
    let archive = probed_files(&directory, &large.gauge);
    let keys = CopyKeys::new(large.trail.clone(), None);

    let copied = copy_one(&large.source, &archive, &keys, &large.row).await;

    assert_eq!(copied.unwrap(), Copied::Done);
    let name = large.row.object_name();
    let written = std::fs::metadata(directory.path().join(&name))
        .unwrap()
        .len();
    assert!(written > 64 << 20, "{written}");
    assert!(large.gauge.total() > 64 << 20, "{}", large.gauge.total());
    assert!(large.gauge.peak() < BOUND, "{}", large.gauge.peak());
}

#[tokio::test]
async fn a_streamed_copy_is_pinned_held_and_found_again_by_a_second_copy() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let archive = archive.holding_new();
    let keys = trail_keys(&world);

    let first = copy_one(&world.source, &archive, &keys, &world.row).await;
    let again = copy_one(&world.source, &archive, &keys, &world.row).await;

    assert_eq!(
        (first.unwrap(), again.unwrap()),
        (Copied::Done, Copied::Done)
    );
    let held = fake.held_versions();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].0, world.row.object_name());
}

#[tokio::test]
async fn bytes_that_do_not_hash_as_recorded_leave_no_copy() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let archive = archive.holding_new();
    let keys = trail_keys(&world);
    let row = CopyRow {
        sha256: Hash([8; 32]),
        ..world.row.clone()
    };

    let refused = copy_one(&world.source, &archive, &keys, &row).await;

    assert!(matches!(refused, Err(CopyError::Invalid(_))), "{refused:?}");
    assert!(archive.read(&row.object_name()).await.unwrap().is_none());
    assert!(fake.held_versions().is_empty());
}

#[tokio::test]
async fn a_failed_stream_leaves_no_copy_in_a_store_of_files() {
    let world = world().await;
    let directory = tempfile::tempdir().unwrap();
    let archive = probed_files(&directory, &Gauge::new());
    let row = CopyRow {
        sha256: Hash([8; 32]),
        ..world.row.clone()
    };

    let refused = copy_one(&world.source, &archive, &trail_keys(&world), &row).await;

    assert!(matches!(refused, Err(CopyError::Invalid(_))), "{refused:?}");
    assert!(archive.list("attachments").await.unwrap().is_empty());
}

#[tokio::test]
async fn the_copy_of_another_attachment_under_the_name_is_refused_as_differing() {
    let world = world().await;
    let archive = memory_archive();
    let keys = trail_keys(&world);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let other = CopyRow {
        attachment_id: Uuid::from_u128(99),
        ..world.row.clone()
    };
    let stored = archive
        .read(&world.row.object_name())
        .await
        .unwrap()
        .unwrap();
    archive
        .create(&other.object_name(), stored.to_vec())
        .await
        .unwrap();

    let refused = copy_one(&world.source, &archive, &keys, &other).await;

    assert!(matches!(refused, Err(CopyError::Differs(_))), "{refused:?}");
}
