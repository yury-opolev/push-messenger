//! The archive: chain continuity across restarts and days, finalize and its refusals.

use bytes::Bytes;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use push_audit::{Assurance, ExpectedRange, Hash, verify_days};
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::finalize::manifest_name;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::sealed::{Identity, ObjectKind, seal};

use crate::common::{at, day, finalized, manifest, memory, names, queued, resume, rows};

async fn list(store: &dyn ObjectStore) -> Vec<Path> {
    use futures_util::TryStreamExt;
    let listed = store.list(None).map_ok(|meta| meta.location);
    listed.try_collect().await.unwrap()
}

#[tokio::test]
async fn the_chain_continues_across_restarts_and_days_and_verifies_complete() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..4), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive
        .append(queued(4..6), at("2026-12-20T11:30:00Z"))
        .await
        .unwrap();

    let recovery = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .unwrap();
    assert_eq!(rows(&recovery), [1, 2, 3, 4, 5]);
    let mut archive = recovery
        .resume(&mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    archive
        .append(queued(6..8), at("2026-12-20T23:59:59Z"))
        .await
        .unwrap();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-22", 3).await;
    assert_eq!(archive.day(), day("2026-12-22"));
    archive
        .append(queued(8..9), at("2026-12-22T00:00:01Z"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-23")).await.unwrap();

    let days = finalized(
        &memory.stores,
        &mut ledger,
        day("2026-12-20"),
        day("2026-12-22"),
    )
    .await;
    let range = ExpectedRange {
        shard: 0,
        from_day: day("2026-12-20"),
        to_day: day("2026-12-22"),
        genesis: Hash::ZERO,
        anchor: Some(days[2].manifest.hash()),
    };
    let verification = verify_days(&range, &days);
    assert_eq!(verification.problems, []);
    assert_eq!(
        (verification.assurance, verification.records),
        (Assurance::Complete, 8)
    );
    assert_eq!(
        days[0].objects.len(),
        3,
        "one object for each hour with records"
    );
    assert_eq!(days[1].manifest.records, 0);
    assert_eq!(days[1].manifest.previous, days[0].manifest.hash());
    assert_eq!(days[2].manifest.previous, days[1].manifest.hash());
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
}

#[tokio::test]
async fn a_recorded_manifest_that_was_changed_stops_the_archive_before_the_next_day() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..2), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    archive
        .append(queued(2..3), at("2026-12-21T10:00:00Z"))
        .await
        .unwrap();
    let mut altered = manifest(&memory.stores, &mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    altered.records += 1;
    let segment = push_audit::Segment {
        day: day("2026-12-20"),
        shard: 0,
    };
    let name = Path::from(manifest_name(segment, 1).as_str());
    let bytes = altered.encode().into_bytes();
    memory.locked.put(&name, bytes.into()).await.unwrap();

    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .err()
        .unwrap();

    let day_21 = day("2026-12-21");
    assert!(
        matches!(
            refused,
            ArchiveError::Unverified { .. } | ArchiveError::Differs(_)
        ),
        "{refused:?}"
    );
    assert!(
        manifest(&memory.stores, &mut ledger, day_21)
            .await
            .is_none()
    );
    assert_eq!(list(memory.staging.as_ref()).await.len(), 1);
}

#[tokio::test]
async fn an_archive_object_that_differs_from_the_staged_day_keeps_the_staging() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    let name = "days/0/2026-12-20/00000000000000000001/10-00000000000000000001.jsonl.zst";
    let identity = Identity {
        name: name.into(),
        kind: ObjectKind::Archive,
        day: day("2026-12-20"),
        shard: 0,
        generation: 1,
    };
    let keys = memory.stores.keys.as_ref();
    let other = seal(keys, "other\n", identity, Vec::new()).await.unwrap();
    memory.stores.locked.create(name, other).await.unwrap();

    let refused = archive.roll(&mut ledger, day("2026-12-21")).await;

    assert!(matches!(refused, Err(ArchiveError::Differs(differs)) if differs == name));
    assert!(
        manifest(&memory.stores, &mut ledger, day("2026-12-20"))
            .await
            .is_none()
    );
    assert_eq!(list(memory.staging.as_ref()).await.len(), 1);
}

#[tokio::test]
async fn a_part_of_an_older_generation_loses_the_fork_and_is_reported() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut older = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    let mut newer = resume(&memory.stores, &mut ledger, "2026-12-20", 2).await;
    older
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    newer
        .append(queued(1..4), at("2026-12-20T10:00:01Z"))
        .await
        .unwrap();

    let recovery = Recovery::find(memory.stores.clone(), &mut ledger, 0, 3)
        .await
        .unwrap();

    assert_eq!(rows(&recovery), [1, 2, 3]);
    let stale = recovery.stale();
    assert_eq!(stale.len(), 1);
    assert!(
        stale[0].ends_with("-00000000000000000001.part"),
        "{stale:?}"
    );
    let mut archive = recovery
        .resume(&mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    let written = manifest(&memory.stores, &mut ledger, day("2026-12-20"))
        .await
        .unwrap();
    assert_eq!(written.records, 3);
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
}

#[tokio::test]
async fn an_object_in_staging_that_is_not_a_part_stops_the_archive() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let stray = Path::from("staging/0/not-a-day/1.part");
    memory
        .staging
        .put(&stray, Bytes::new().into())
        .await
        .unwrap();

    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 1).await;

    assert!(matches!(refused, Err(ArchiveError::Invalid(_))));
}

#[tokio::test]
async fn a_clock_behind_the_open_day_stages_nothing() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-21", 1).await;

    let refused = archive
        .append(queued(1..2), at("2026-12-20T23:59:59Z"))
        .await;

    assert!(matches!(refused, Err(ArchiveError::ClockBehind { .. })));
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    let later = at("2026-12-21T00:00:01Z");
    archive.append(queued(1..2), later).await.unwrap();
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);
}

#[tokio::test]
async fn a_day_of_records_is_stored_much_smaller_than_its_text() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    for batch in 0..20 {
        let first = 1 + batch * 100;
        let at = at("2026-12-20T10:00:00Z");
        archive
            .append(queued(first..first + 100), at)
            .await
            .unwrap();
    }
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();

    let days = finalized(
        &memory.stores,
        &mut ledger,
        day("2026-12-20"),
        day("2026-12-20"),
    )
    .await;
    let text = days[0].objects[0].text.len();
    let mut sealed = 0;
    for name in names(&memory.stores.locked, "days").await {
        sealed += memory
            .stores
            .locked
            .read(&name)
            .await
            .unwrap()
            .unwrap()
            .len();
    }
    assert_eq!(days[0].manifest.records, 2000);
    assert!(
        sealed * 2 < text,
        "{sealed} bytes stored for {text} bytes of text"
    );
}
