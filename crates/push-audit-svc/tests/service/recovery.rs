//! Restarts: no outbox row is chained twice, and a half-cleaned day settles.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit::Segment;
use push_audit_svc::archive::finalize::manifest_name;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::sealed::{open, seal};
use push_audit_svc::archive::{ArchiveError, Stores};
use push_audit_svc::sink::{Durability, SinkError, TrailStore};

use crate::common::{at, day, manifest, memory, names, queued, resume, rows};
use crate::faulty::Faulty;

#[tokio::test]
async fn two_crashes_around_midnight_keep_the_rows_of_the_last_part_until_they_are_acknowledged() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..4), at("2026-12-20T23:59:58Z"))
        .await
        .unwrap();

    let first = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .unwrap();
    assert_eq!(rows(&first), [1, 2, 3]);
    drop(first);
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);

    let second = Recovery::find(memory.stores.clone(), &mut ledger, 0, 3)
        .await
        .unwrap();
    assert_eq!(
        rows(&second),
        [1, 2, 3],
        "the rows are found again after the second crash"
    );
    let archive = second.resume(&mut ledger, day("2026-12-21")).await.unwrap();
    assert_eq!(archive.day(), day("2026-12-21"));
    assert_eq!(
        manifest(&memory.stores, &mut ledger, day("2026-12-20"))
            .await
            .unwrap()
            .records,
        3
    );
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
}

#[tokio::test]
async fn a_finalized_day_whose_parts_were_partly_deleted_settles_at_the_next_start() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let faulty = Arc::new(Faulty::over(memory.staging.clone()));
    let flaky = Stores {
        staging: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut archive = resume(&flaky, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive
        .append(queued(3..5), at("2026-12-20T11:00:00Z"))
        .await
        .unwrap();
    faulty.refuse_deletes_after(1);

    assert!(archive.roll(&mut ledger, day("2026-12-21")).await.is_err());
    let written = manifest(&memory.stores, &mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);

    let recovery = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .unwrap();
    assert_eq!(rows(&recovery), [3, 4]);
    assert!(recovery.stale().is_empty());
    let archive = recovery
        .resume(&mut ledger, day("2026-12-21"))
        .await
        .unwrap();

    assert_eq!(archive.day(), day("2026-12-21"));
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    assert_eq!(
        manifest(&memory.stores, &mut ledger, day("2026-12-20")).await,
        Some(written)
    );
}

#[tokio::test]
async fn a_part_under_another_name_or_with_other_rows_is_refused_before_its_rows_count() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 4).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    let name = names(&memory.stores.staging, "staging").await.remove(0);
    let sealed = memory.stores.staging.read(&name).await.unwrap().unwrap();
    let keys = memory.stores.keys.as_ref();
    let opened = open(keys, &sealed, &name).await.unwrap();

    let moved = name.replace("-00000000000000000004", "-00000000000000000009");
    memory
        .staging
        .put(&Path::from(moved.as_str()), sealed.clone().into())
        .await
        .unwrap();
    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 5).await;
    assert!(matches!(refused, Err(ArchiveError::Invalid(_))));
    memory
        .staging
        .delete(&Path::from(moved.as_str()))
        .await
        .unwrap();

    let fewer_rows = seal(keys, &opened.text, opened.identity, vec![1])
        .await
        .unwrap();
    memory
        .staging
        .put(&Path::from(name.as_str()), fewer_rows.into())
        .await
        .unwrap();
    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 5).await;
    assert!(matches!(refused, Err(ArchiveError::Invalid(_))));
}

/// Syncs that fail while `failing` is set, and remember what they synced.
#[derive(Debug, Default)]
struct Flaky {
    failing: AtomicBool,
    synced: Mutex<Vec<String>>,
}

impl Flaky {
    fn fail(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    fn synced(&self, name: &str) -> bool {
        self.synced
            .lock()
            .unwrap()
            .iter()
            .any(|synced| synced == name)
    }
}

impl Durability for Flaky {
    fn sync(&self, name: &str, created: bool) -> std::io::Result<()> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("the disk refused"));
        }
        if created {
            self.synced.lock().unwrap().push(name.to_string());
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_visible_object_whose_sync_failed_is_synced_again_before_its_rows_or_parts_go() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let flaky = Arc::new(Flaky::default());
    let stores = Stores {
        locked: TrailStore::durable(memory.locked.clone(), flaky.clone()),
        staging: TrailStore::durable(memory.staging.clone(), flaky.clone()),
        ..memory.stores.clone()
    };
    let mut archive = resume(&stores, &mut ledger, "2026-12-20", 1).await;
    flaky.fail(true);

    let appended = archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await;
    assert!(matches!(
        appended,
        Err(ArchiveError::Sink(SinkError::Sync(_)))
    ));
    let part = names(&stores.staging, "staging").await.remove(0);
    assert!(
        Recovery::find(stores.clone(), &mut ledger, 0, 2)
            .await
            .is_err(),
        "no rows before a sync"
    );
    flaky.fail(false);
    let recovery = Recovery::find(stores.clone(), &mut ledger, 0, 3)
        .await
        .unwrap();
    assert_eq!(rows(&recovery), [1, 2]);
    assert!(flaky.synced(&part));

    let mut archive = recovery
        .resume(&mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    flaky.fail(true);
    assert!(archive.roll(&mut ledger, day("2026-12-21")).await.is_err());
    assert_eq!(
        names(&stores.staging, "staging").await,
        std::slice::from_ref(&part)
    );
    let objects = names(&stores.locked, "days").await;
    assert_eq!(
        objects.len(),
        1,
        "the object is visible though its sync failed"
    );
    flaky.fail(false);
    flaky.synced.lock().unwrap().clear();

    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    assert!(
        flaky.synced(&objects[0]),
        "the existing object is synced again"
    );
    assert!(flaky.synced(&manifest_name(segment("2026-12-20"), 3)));
    assert!(names(&stores.staging, "staging").await.is_empty());
}

fn segment(text: &str) -> Segment {
    Segment {
        day: day(text),
        shard: 0,
    }
}

#[tokio::test]
async fn the_latest_manifest_is_synced_again_before_its_hash_starts_the_next_day() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let flaky = Arc::new(Flaky::default());
    let stores = Stores {
        locked: TrailStore::durable(memory.locked.clone(), flaky.clone()),
        ..memory.stores.clone()
    };
    let mut archive = resume(&stores, &mut ledger, "2026-12-20", 1).await;
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    flaky.fail(true);
    flaky.synced.lock().unwrap().clear();

    let refused = Recovery::find(stores.clone(), &mut ledger, 0, 2).await;

    assert!(matches!(
        refused,
        Err(ArchiveError::Sink(SinkError::Sync(_)))
    ));
    assert!(
        names(&stores.staging, "staging").await.is_empty(),
        "nothing chained"
    );
    flaky.fail(false);
    let recovery = Recovery::find(stores.clone(), &mut ledger, 0, 3)
        .await
        .unwrap();
    assert!(flaky.synced(&manifest_name(segment("2026-12-20"), 1)));
    let mut archive = recovery
        .resume(&mut ledger, day("2026-12-21"))
        .await
        .unwrap();
    archive
        .append(queued(1..2), at("2026-12-21T10:00:00Z"))
        .await
        .unwrap();
    assert_eq!(names(&stores.staging, "staging").await.len(), 1);
}
