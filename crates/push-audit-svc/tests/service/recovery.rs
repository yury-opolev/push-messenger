//! Restarts: no outbox row is chained twice, and a half-cleaned day settles.

use std::sync::Arc;

use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::sealed::{open, seal};
use push_audit_svc::archive::{ArchiveError, Stores};
use push_audit_svc::sink::TrailStore;

use crate::common::{at, day, manifest, memory, names, queued, resume};
use crate::faulty::Faulty;

#[tokio::test]
async fn two_crashes_around_midnight_keep_the_rows_of_the_last_part_until_they_are_acknowledged() {
    let memory = memory();
    let mut archive = resume(&memory.stores, "2026-12-20", 1).await;
    archive
        .append(queued(1..4), at("2026-12-20T23:59:58Z"))
        .await
        .unwrap();

    let first = Recovery::find(memory.stores.clone(), 0, 2).await.unwrap();
    assert_eq!(first.chained(), [1, 2, 3]);
    drop(first);
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);

    let second = Recovery::find(memory.stores.clone(), 0, 3).await.unwrap();
    assert_eq!(
        second.chained(),
        [1, 2, 3],
        "the rows are found again after the second crash"
    );
    let archive = second.resume(day("2026-12-21")).await.unwrap();
    assert_eq!(archive.day(), day("2026-12-21"));
    assert_eq!(
        manifest(&memory.stores, day("2026-12-20"))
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
    let faulty = Arc::new(Faulty::over(memory.staging.clone()));
    let flaky = Stores {
        staging: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut archive = resume(&flaky, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive
        .append(queued(3..5), at("2026-12-20T11:00:00Z"))
        .await
        .unwrap();
    faulty.refuse_deletes_after(1);

    assert!(archive.roll(day("2026-12-21")).await.is_err());
    let written = manifest(&memory.stores, day("2026-12-20")).await.unwrap();
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);

    let recovery = Recovery::find(memory.stores.clone(), 0, 2).await.unwrap();
    assert_eq!(recovery.chained(), [3, 4]);
    assert!(recovery.stale().is_empty());
    let archive = recovery.resume(day("2026-12-21")).await.unwrap();

    assert_eq!(archive.day(), day("2026-12-21"));
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    assert_eq!(
        manifest(&memory.stores, day("2026-12-20")).await,
        Some(written)
    );
}

#[tokio::test]
async fn a_part_under_another_name_or_with_other_rows_is_refused_before_its_rows_count() {
    let memory = memory();
    let mut archive = resume(&memory.stores, "2026-12-20", 4).await;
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
    let refused = Recovery::find(memory.stores.clone(), 0, 5).await;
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
    let refused = Recovery::find(memory.stores.clone(), 0, 5).await;
    assert!(matches!(refused, Err(ArchiveError::Invalid(_))));
}
