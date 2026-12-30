use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use object_store::memory::InMemory;
use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use push_blob::encryption::EncryptedBlobStore;
use push_blob::keys::LocalKeyWrapper;
use push_blob::memory::MemoryBlobStore;
use sha2::{Digest, Sha256};

use super::open::{Found, open_copy};
use super::*;
use crate::erasure::{DataKeys, MemoryKeys, Month};
use crate::sink::TrailStore;
use crate::sink::bucket::Tier;
use crate::sink::fake_bucket::{DeleteAnswer, FakeVersionedBucket, Settings};

const PLAIN: &[u8] = b"the bytes of an attachment, in several segments";
const DAY: &str = "2026-12-20";

/// A queue in memory that remembers what the job did to it.
#[derive(Default)]
struct Queue {
    rows: Vec<CopyRow>,
    done: Vec<Uuid>,
    failed: Vec<(Uuid, String)>,
    retried: Vec<Uuid>,
    released: Vec<Uuid>,
    /// Fails done, as a lost connection would.
    fail_done: bool,
}

#[async_trait]
impl CopyQueue for Queue {
    async fn due(&mut self, limit: u32) -> Result<Vec<CopyRow>, CopyError> {
        Ok(self.rows.iter().take(limit as usize).cloned().collect())
    }

    async fn done(&mut self, row: &CopyRow) -> Result<(), CopyError> {
        if self.fail_done {
            return Err(CopyError::Invalid("the queue is gone".into()));
        }
        self.done.push(row.object_id);
        Ok(())
    }

    async fn failed(&mut self, row: &CopyRow, reason: &str) -> Result<(), CopyError> {
        self.failed.push((row.object_id, reason.to_string()));
        Ok(())
    }

    async fn retry(&mut self, row: &CopyRow) -> Result<(), CopyError> {
        self.retried.push(row.object_id);
        Ok(())
    }

    async fn release(&mut self, rows: &[CopyRow]) -> Result<(), CopyError> {
        self.released.extend(rows.iter().map(|row| row.object_id));
        Ok(())
    }
}

/// An attachment store that holds one encrypted attachment, and the row that queues its copy.
pub(crate) struct World {
    pub source: AttachmentSource,
    pub blobs: Arc<MemoryBlobStore>,
    pub row: CopyRow,
    pub trail: Arc<LocalKeyWrapper>,
}

pub(crate) fn attachment_keys() -> Arc<LocalKeyWrapper> {
    Arc::new(LocalKeyWrapper::from_keys([9; 32], None))
}

pub(crate) async fn world() -> World {
    let blobs = Arc::new(MemoryBlobStore::default());
    let encrypted = EncryptedBlobStore::new(blobs.clone(), attachment_keys(), 8).unwrap();
    let id = AttachmentId(Uuid::now_v7());
    let body = Box::pin(stream::once(async { Ok(Bytes::from_static(PLAIN)) }));
    let size = PLAIN.len() as u64;
    let envelope = encrypted.put(id, body, size, size).await.unwrap();
    let source = AttachmentSource::new(blobs.clone(), attachment_keys());
    let row = CopyRow {
        object_id: id.0,
        attachment_id: id.0,
        subject: Uuid::from_u128(5),
        day: DAY.parse().unwrap(),
        envelope: serde_json::to_string(&envelope).unwrap(),
        sha256: Hash(Sha256::digest(PLAIN).into()),
        queued_at: "2026-12-20T10:00:00Z".parse().unwrap(),
        attempts: 0,
    };
    World {
        source,
        blobs,
        row,
        trail: Arc::new(LocalKeyWrapper::from_keys([2; 32], None)),
    }
}

use push_domain::AttachmentId;
use uuid::Uuid;

pub(crate) mod streaming;

pub(crate) async fn collect(found: Found) -> Vec<u8> {
    let Found::Plain(plain) = found else {
        panic!("the copy has no plain bytes");
    };
    let parts: Vec<Bytes> = plain.body.try_collect().await.unwrap();
    parts.concat()
}

fn memory_archive() -> TrailStore {
    TrailStore::new(Arc::new(InMemory::new()))
}

fn trail_keys(world: &World) -> CopyKeys {
    CopyKeys::new(world.trail.clone(), None)
}

async fn run(
    world: &World,
    queue: &mut Queue,
    archive: &TrailStore,
    keys: &CopyKeys,
) -> CopyReport {
    copy_due(queue, &world.source, archive, keys, 10)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_copy_opens_to_the_original_bytes_and_their_hash() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    let mut queue = Queue {
        rows: vec![world.row.clone()],
        ..Queue::default()
    };

    let report = run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(
        report,
        CopyReport {
            copied: 1,
            failed: 0,
            retried: 0
        }
    );
    assert_eq!(queue.done, [world.row.object_id]);
    let name = world.row.object_name();
    assert_eq!(
        name,
        format!("attachments/{DAY}/{}", world.row.attachment_id)
    );
    let found = open_copy(&archive, &keys, &name, world.row.sha256)
        .await
        .unwrap();
    assert_eq!(collect(found).await, PLAIN);
    let stored = archive.read(&name).await.unwrap().unwrap();
    assert!(!stored.windows(PLAIN.len()).any(|window| window == PLAIN));
}

#[tokio::test]
async fn copying_again_after_a_crash_changes_nothing() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));

    let first = copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let again = copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();

    assert_eq!((first, again), (Copied::Done, Copied::Done));
    assert_eq!(archive.list("attachments").await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_object_of_that_name_with_other_bytes_is_refused() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    archive
        .create(&world.row.object_name(), b"{}\nother".to_vec())
        .await
        .unwrap();

    let refused = copy_one(&world.source, &archive, &keys, &world.row).await;

    assert!(matches!(
        refused,
        Err(CopyError::Invalid(_) | CopyError::Differs(_))
    ));
}

#[tokio::test]
async fn an_object_the_store_lost_is_recorded_as_a_failed_copy() {
    let mut world = world().await;
    world.row.object_id = Uuid::from_u128(77);
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    let mut queue = Queue {
        rows: vec![world.row.clone()],
        ..Queue::default()
    };

    let report = run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(
        report,
        CopyReport {
            copied: 0,
            failed: 1,
            retried: 0
        }
    );
    assert_eq!(
        queue.failed,
        [(Uuid::from_u128(77), "source_missing".to_string())]
    );
    assert!(archive.list("attachments").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_row_that_can_never_be_copied_is_failed_at_once() {
    let mut world = world().await;
    world.row.envelope = "not json".into();
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    let mut queue = Queue {
        rows: vec![world.row.clone()],
        ..Queue::default()
    };

    let report = run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(
        report,
        CopyReport {
            copied: 0,
            failed: 1,
            retried: 0
        }
    );
    assert_eq!(queue.failed[0].1, "invalid_row");
}

#[tokio::test]
async fn a_different_object_of_that_name_is_failed_as_differing() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    archive
        .create(&world.row.object_name(), b"{}\nother".to_vec())
        .await
        .unwrap();
    let mut queue = Queue {
        rows: vec![world.row.clone()],
        ..Queue::default()
    };

    run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(queue.failed[0].1, "object_differs");
}

#[tokio::test]
async fn an_outage_is_retried_however_many_times_it_has_failed() {
    let world = world().await;
    let settings = Settings {
        extend: DeleteAnswer::Refuse,
        ..Settings::azure()
    };
    let (archive, _fake) = FakeVersionedBucket::store(settings);
    let archive = archive.requiring_lock(400);
    let keys = trail_keys(&world);
    let mut row = world.row.clone();
    row.attempts = 5_000;
    let mut queue = Queue {
        rows: vec![row],
        ..Queue::default()
    };

    let report = run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(
        report,
        CopyReport {
            copied: 0,
            failed: 0,
            retried: 1
        }
    );
    assert!(queue.failed.is_empty());
}

#[tokio::test]
async fn a_copy_whose_lock_is_too_short_keeps_its_row() {
    let world = world().await;
    let settings = Settings {
        extend: DeleteAnswer::Refuse,
        ..Settings::azure()
    };
    let (archive, _fake) = FakeVersionedBucket::store(settings);
    let archive = archive.requiring_lock(400);
    let keys = trail_keys(&world);
    let mut queue = Queue {
        rows: vec![world.row.clone()],
        ..Queue::default()
    };

    let report = run(&world, &mut queue, &archive, &keys).await;

    assert_eq!(
        report,
        CopyReport {
            copied: 0,
            failed: 0,
            retried: 1
        }
    );
    assert!(
        queue.done.is_empty(),
        "the row stays until the lock is proven"
    );
}

#[tokio::test]
async fn shredding_the_senders_key_makes_the_copied_bytes_unrecoverable() {
    let world = world().await;
    let archive = memory_archive();
    let data = Arc::new(MemoryKeys::new(world.trail.clone()));
    let keys = CopyKeys::new(world.trail.clone(), Some(data.clone()));
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let name = world.row.object_name();
    let before = open_copy(&archive, &keys, &name, world.row.sha256)
        .await
        .unwrap();

    let month: Month = "2026-12".parse().unwrap();
    let reason = "erasure_request".parse().unwrap();
    data.destroy(world.row.subject, month, &BTreeSet::new(), &reason)
        .await
        .unwrap();
    let after = open_copy(&archive, &keys, &name, world.row.sha256)
        .await
        .unwrap();

    assert_eq!(collect(before).await, PLAIN);
    assert!(matches!(&after, Found::Unrecoverable(reason) if reason == "erasure_request"));
}

#[tokio::test]
async fn bytes_copied_after_the_key_was_shredded_are_unrecoverable_at_once() {
    let world = world().await;
    let archive = memory_archive();
    let data = Arc::new(MemoryKeys::new(world.trail.clone()));
    let keys = CopyKeys::new(world.trail.clone(), Some(data.clone()));
    let month: Month = "2026-12".parse().unwrap();
    data.current(world.row.subject, month).await.unwrap();
    let reason = "erasure_request".parse().unwrap();
    data.destroy(world.row.subject, month, &BTreeSet::new(), &reason)
        .await
        .unwrap();
    let row = CopyRow {
        queued_at: Timestamp("2026-12-20T09:00:00Z".parse().unwrap()),
        ..world.row.clone()
    };

    copy_one(&world.source, &archive, &keys, &row)
        .await
        .unwrap();
    let found = open_copy(&archive, &keys, &row.object_name(), row.sha256)
        .await
        .unwrap();

    assert!(matches!(found, Found::Unrecoverable(_)));
}

#[tokio::test]
async fn a_copy_in_the_archive_tier_is_asked_back_and_not_read() {
    let world = world().await;
    let (archive, fake) = FakeVersionedBucket::store(Settings::azure());
    let keys = trail_keys(&world);
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();
    let name = world.row.object_name();
    fake.set_tier(&name, Tier::Archive);

    let found = open_copy(&archive, &keys, &name, world.row.sha256)
        .await
        .unwrap();

    assert!(matches!(found, Found::Rehydrating));
    assert_eq!(fake.rehydrations().len(), 1);
}

#[tokio::test]
async fn a_copy_that_is_not_there_yet_is_pending_and_a_wrong_hash_is_refused() {
    let world = world().await;
    let (archive, keys) = (memory_archive(), trail_keys(&world));
    let name = world.row.object_name();
    let pending = open_copy(&archive, &keys, &name, world.row.sha256)
        .await
        .unwrap();
    copy_one(&world.source, &archive, &keys, &world.row)
        .await
        .unwrap();

    let wrong = open_copy(&archive, &keys, &name, Hash([1; 32])).await;

    assert!(matches!(pending, Found::Pending));
    assert!(matches!(wrong, Err(CopyError::Invalid(_))));
}

#[tokio::test]
async fn the_object_name_is_the_one_the_record_of_the_send_gives() {
    let day: Day = DAY.parse().unwrap();
    let id = AttachmentId(Uuid::from_u128(40));
    let row = CopyRow {
        attachment_id: id.0,
        day,
        ..world().await.row
    };

    assert_eq!(
        row.object_name(),
        push_domain::audit::attachment_object_name(day, id)
    );
}
