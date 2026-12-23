//! Copies of large attachments, with the bytes in flight measured. The plain bytes are made
//! one megabyte at a time and the stores are local files, so no test holds a whole object.

use std::sync::{Arc, Mutex};

use crate::sink::{SinkError, VersionedBucket};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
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

type Hook = Arc<dyn Fn() -> futures_util::future::BoxFuture<'static, ()> + Send + Sync>;

/// A source that changes what a whole read of the object hands out: it flips a bit of each
/// part, or runs `hook` after the last part. Reads of a range are left as they are.
struct Hooked {
    inner: Arc<dyn push_domain::BlobStore>,
    flip: bool,
    hook: Option<Hook>,
}

#[async_trait]
impl push_domain::BlobStore for Hooked {
    async fn put(
        &self,
        id: AttachmentId,
        body: push_domain::ByteStream,
        max: u64,
    ) -> push_domain::DomainResult<u64> {
        self.inner.put(id, body, max).await
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<std::ops::Range<u64>>,
    ) -> push_domain::DomainResult<Option<push_domain::BlobRead>> {
        let whole = range.is_none();
        let Some(read) = self.inner.get(id, range).await? else {
            return Ok(None);
        };
        let (flip, hook) = (self.flip && whole, self.hook.clone().filter(|_| whole));
        let body = read.body.map_ok(move |part| match flip {
            true => Bytes::from(part.iter().map(|byte| byte ^ 1).collect::<Vec<u8>>()),
            false => part,
        });
        let after = stream::iter(hook)
            .then(|hook| hook())
            .filter_map(|()| async { None });
        Ok(Some(push_domain::BlobRead {
            body: Box::pin(body.chain(after)),
            ..read
        }))
    }

    async fn delete(&self, id: AttachmentId) -> push_domain::DomainResult<()> {
        self.inner.delete(id).await
    }

    async fn list(
        &self,
        before: chrono::DateTime<chrono::Utc>,
        page: Option<String>,
    ) -> push_domain::DomainResult<push_domain::BlobPage> {
        self.inner.list(before, page).await
    }
}

fn hooked(world: &World, flip: bool, hook: Option<Hook>) -> AttachmentSource {
    let inner = world.blobs.clone();
    AttachmentSource::new(Arc::new(Hooked { inner, flip, hook }), attachment_keys())
}

#[tokio::test]
async fn bytes_that_change_between_the_two_reads_leave_no_copy() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let source = hooked(&world, true, None);

    let refused = copy_one(&source, &archive, &trail_keys(&world), &world.row).await;

    assert!(refused.is_err(), "{refused:?}");
    assert!(
        archive
            .read(&world.row.object_name())
            .await
            .unwrap()
            .is_none()
    );
    assert!(fake.held_versions().is_empty());
}

#[tokio::test]
async fn a_second_version_after_the_write_fails_the_copy_loudly() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let name = world.row.object_name();
    let racing = fake.clone();
    let hook: Hook = Arc::new(move || {
        let (racing, name) = (racing.clone(), name.clone());
        Box::pin(async move {
            racing.replace(&name, b"other".to_vec()).await.unwrap();
        })
    });
    let source = hooked(&world, false, Some(hook));

    let copied = copy_one(&source, &archive, &trail_keys(&world), &world.row).await;

    assert!(
        matches!(copied, Err(CopyError::Archive(SinkError::Shadowed(_)))),
        "{copied:?}"
    );
}

#[tokio::test]
async fn rows_that_a_failing_queue_leaves_unsettled_are_released() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    let mut queue = Queue {
        fail_done: true,
        ..Queue::default()
    };
    let rows = vec![world.row.clone()];

    let failed = copy_rows(&mut queue, rows, &world.source, &archive, &keys).await;

    assert!(failed.is_err());
    assert_eq!(queue.released, [world.row.object_id]);
}

#[tokio::test]
async fn a_shadowed_copy_keeps_its_row_and_is_counted_as_an_alert() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let keys = trail_keys(&world);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    fake.replace(&world.row.object_name(), b"other".to_vec())
        .await
        .unwrap();
    let before = shadowed_total();
    let mut queue = Queue::default();

    let report = copy_rows(
        &mut queue,
        vec![world.row.clone()],
        &world.source,
        &archive,
        &keys,
    )
    .await
    .unwrap();

    assert_eq!((report.copied, report.retried), (0, 1));
    assert_eq!(queue.retried, [world.row.object_id]);
    assert!(shadowed_total() > before);
}
