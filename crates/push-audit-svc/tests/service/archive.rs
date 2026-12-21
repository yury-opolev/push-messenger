//! The archive: chain continuity across restarts and days, finalize and its refusals.

use crate::common::{at, day, finalized, manifest, memory, queued};
use bytes::Bytes;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use push_audit::{Assurance, ExpectedRange, Hash, verify_days};
use push_audit_svc::archive::sealed::seal;
use push_audit_svc::archive::{Archive, ArchiveError};
use push_audit_svc::sink::SinkError;

async fn open(memory: &crate::common::Memory, today: &str) -> Archive {
    let reopened = Archive::open(memory.stores.clone(), 0, day(today)).await;
    reopened.unwrap().archive
}

/// Every object of `store`, to put back later as a crash would have left them.
async fn snapshot(store: &dyn ObjectStore) -> Vec<(Path, Bytes)> {
    let mut objects = Vec::new();
    for name in list(store).await {
        let bytes = store.get(&name).await.unwrap().bytes().await.unwrap();
        objects.push((name, bytes));
    }
    objects
}

async fn list(store: &dyn ObjectStore) -> Vec<Path> {
    use futures_util::TryStreamExt;
    store
        .list(None)
        .map_ok(|meta| meta.location)
        .try_collect()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_chain_continues_across_restarts_and_days_and_verifies_complete() {
    let memory = memory();
    let first = Archive::open(memory.stores.clone(), 0, day("2026-12-20"))
        .await
        .unwrap();
    assert!(first.chained.is_empty());
    let mut archive = first.archive;
    archive
        .append(queued(1..4), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive
        .append(queued(4..6), at("2026-12-20T11:30:00Z"))
        .await
        .unwrap();

    let reopened = Archive::open(memory.stores.clone(), 0, day("2026-12-20"))
        .await
        .unwrap();
    assert_eq!(reopened.chained, [4, 5]);
    let mut archive = reopened.archive;
    archive
        .append(queued(6..8), at("2026-12-20T23:59:59Z"))
        .await
        .unwrap();
    let mut archive = open(&memory, "2026-12-22").await;
    assert_eq!(archive.day(), day("2026-12-22"));
    archive
        .append(queued(8..9), at("2026-12-22T00:00:01Z"))
        .await
        .unwrap();
    archive.roll(day("2026-12-23")).await.unwrap();

    let days = finalized(&memory.stores, day("2026-12-20"), day("2026-12-22")).await;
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
    assert!(
        memory
            .stores
            .staging
            .list("staging")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_restart_after_finalize_but_before_staging_was_deleted_settles_the_day() {
    let memory = memory();
    let mut archive = open(&memory, "2026-12-20").await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    let staged = snapshot(memory.staging.as_ref()).await;
    archive.roll(day("2026-12-21")).await.unwrap();
    let written = manifest(&memory.stores, day("2026-12-20")).await.unwrap();
    for (name, bytes) in staged {
        memory.staging.put(&name, bytes.into()).await.unwrap();
    }

    let reopened = Archive::open(memory.stores.clone(), 0, day("2026-12-21"))
        .await
        .unwrap();

    assert_eq!(reopened.chained, [1, 2]);
    assert_eq!(reopened.archive.day(), day("2026-12-21"));
    assert!(list(memory.staging.as_ref()).await.is_empty());
    assert_eq!(
        manifest(&memory.stores, day("2026-12-20")).await,
        Some(written)
    );
}

#[tokio::test]
async fn a_day_that_does_not_link_to_the_manifest_before_it_is_never_written_or_unstaged() {
    let memory = memory();
    let mut archive = open(&memory, "2026-12-20").await;
    archive
        .append(queued(1..2), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive.roll(day("2026-12-21")).await.unwrap();
    archive
        .append(queued(2..3), at("2026-12-21T10:00:00Z"))
        .await
        .unwrap();
    let mut altered = manifest(&memory.stores, day("2026-12-20")).await.unwrap();
    altered.records += 1;
    let name = Path::from("manifests/0/2026-12-20.json");
    memory
        .locked
        .put(&name, altered.encode().into_bytes().into())
        .await
        .unwrap();

    let refused = Archive::open(memory.stores.clone(), 0, day("2026-12-22")).await;

    assert!(
        matches!(refused, Err(ArchiveError::Unverified { day: refused, .. }) if refused == day("2026-12-21"))
    );
    assert!(manifest(&memory.stores, day("2026-12-21")).await.is_none());
    assert_eq!(list(memory.staging.as_ref()).await.len(), 1);
}

#[tokio::test]
async fn an_archive_object_that_differs_from_the_staged_day_keeps_the_staging() {
    let memory = memory();
    let mut archive = open(&memory, "2026-12-20").await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    let other = seal(memory.stores.keys.as_ref(), "other\n", Vec::new())
        .await
        .unwrap();
    let name = "days/0/2026-12-20/10-00000000000000000001.jsonl.zst";
    memory.stores.locked.create(name, other).await.unwrap();

    let refused = archive.roll(day("2026-12-21")).await;

    assert!(matches!(refused, Err(ArchiveError::Differs(differs)) if differs == name));
    assert!(manifest(&memory.stores, day("2026-12-20")).await.is_none());
    assert_eq!(list(memory.staging.as_ref()).await.len(), 1);
}

#[tokio::test]
async fn a_second_writer_of_the_same_chain_collides_instead_of_forking_it() {
    let memory = memory();
    let mut first = open(&memory, "2026-12-20").await;
    let mut second = open(&memory, "2026-12-20").await;
    first
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();

    let collided = second
        .append(queued(3..4), at("2026-12-20T10:00:01Z"))
        .await;
    assert!(matches!(
        collided,
        Err(ArchiveError::Sink(SinkError::Exists(_)))
    ));

    first
        .append(queued(3..4), at("2026-12-20T10:00:02Z"))
        .await
        .unwrap();
    first.roll(day("2026-12-21")).await.unwrap();
    let written = manifest(&memory.stores, day("2026-12-20")).await.unwrap();
    assert_eq!(written.records, 3);
}

#[tokio::test]
async fn an_object_in_staging_that_is_not_a_part_stops_the_archive() {
    let memory = memory();
    let stray = Path::from("staging/0/not-a-day/1.part");
    memory
        .staging
        .put(&stray, Bytes::new().into())
        .await
        .unwrap();

    let refused = Archive::open(memory.stores.clone(), 0, day("2026-12-20")).await;

    assert!(matches!(refused, Err(ArchiveError::Invalid(_))));
}

#[tokio::test]
async fn a_day_of_records_is_stored_much_smaller_than_its_text() {
    let memory = memory();
    let mut archive = open(&memory, "2026-12-20").await;
    for batch in 0..20 {
        let first = 1 + batch * 100;
        archive
            .append(queued(first..first + 100), at("2026-12-20T10:00:00Z"))
            .await
            .unwrap();
    }
    archive.roll(day("2026-12-21")).await.unwrap();

    let days = finalized(&memory.stores, day("2026-12-20"), day("2026-12-20")).await;
    let text = days[0].objects[0].text.len();
    let stored = snapshot(memory.locked.as_ref()).await;
    let sealed: usize = stored
        .iter()
        .filter(|(name, _)| name.as_ref().starts_with("days/"))
        .map(|(_, bytes)| bytes.len())
        .sum();
    assert_eq!(days[0].manifest.records, 2000);
    assert!(
        sealed * 2 < text,
        "{sealed} bytes stored for {text} bytes of text"
    );
}
