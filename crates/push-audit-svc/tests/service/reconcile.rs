//! A restart matches staging and the archive with the ledger: late uploads of days the chain
//! does not cover, and an archive the ledger does not account for.

use std::sync::Arc;

use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit::{ChainWriter, Hash, Segment};
use push_audit_svc::archive::ledger::{ChainStart, Ledger, PartAck};
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::{ArchiveError, Stores, staging};
use push_audit_svc::sink::TrailStore;

use crate::common::{MemoryLedger, at, day, manifest, memory, names, queued, record, resume, rows};
use crate::faulty::Faulty;

fn segment(text: &str) -> Segment {
    Segment {
        day: day(text),
        shard: 0,
    }
}

#[tokio::test]
async fn a_first_day_upload_landing_after_a_takeover_on_day_two_is_stale() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let faulty = Arc::new(Faulty::over(memory.staging.clone()));
    let held = Stores {
        staging: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut first = resume(&held, &mut ledger, "2026-12-20", 1).await;
    let gate = faulty.hold_uploads();
    let upload =
        tokio::spawn(async move { first.append(queued(1..3), at("2026-12-20T10:00:00Z")).await });
    faulty.waiting.notified().await;

    let mut second = resume(&memory.stores, &mut ledger, "2026-12-21", 2).await;
    let moved = second
        .append(queued(1..3), at("2026-12-21T10:00:00Z"))
        .await;
    ledger
        .acknowledge(&moved.unwrap().unwrap(), 2)
        .await
        .unwrap();
    second.roll(&mut ledger, day("2026-12-22")).await.unwrap();
    gate.add_permits(1);
    upload.await.unwrap().unwrap();
    assert_eq!(
        names(&memory.stores.staging, "staging/0/2026-12-20")
            .await
            .len(),
        1
    );

    let recovery = Recovery::find(memory.stores.clone(), &mut ledger, 0, 3)
        .await
        .unwrap();
    assert_eq!(recovery.stale().len(), 1);
    assert!(rows(&recovery).is_empty());
    recovery
        .resume(&mut ledger, day("2026-12-22"))
        .await
        .unwrap();

    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    let first_day = manifest(&memory.stores, &mut ledger, day("2026-12-20")).await;
    assert_eq!(
        first_day.unwrap().records,
        0,
        "the chain started on the first day"
    );
    let second_day = manifest(&memory.stores, &mut ledger, day("2026-12-21")).await;
    assert_eq!(second_day.unwrap().records, 2);
}

/// Stages a part of `day` that no chain covers, from outbox row `row`.
async fn stray_part(stores: &Stores, day_text: &str, row: i64) -> PartAck {
    let segment = segment(day_text);
    let mut writer = ChainWriter::new(segment, Hash::ZERO);
    let line = writer
        .append(record(1), at(&format!("{day_text}T10:00:00Z")))
        .unwrap();
    let written = staging::write(stores, segment, 9, &[line], vec![row]).await;
    PartAck {
        shard: 0,
        day: segment.day,
        name: written.unwrap().unwrap(),
        outbox: vec![row],
    }
}

#[tokio::test]
async fn a_part_before_the_chain_start_is_stale_unless_its_rows_were_acknowledged() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    resume(&memory.stores, &mut ledger, "2026-12-21", 1).await;
    let stray = stray_part(&memory.stores, "2026-12-20", 7).await;

    let recovery = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .unwrap();
    assert_eq!(recovery.stale(), std::slice::from_ref(&stray.name));
    recovery
        .resume(&mut ledger, day("2026-12-21"))
        .await
        .unwrap();
    assert!(names(&memory.stores.staging, "staging").await.is_empty());

    let acknowledged = stray_part(&memory.stores, "2026-12-20", 8).await;
    ledger.acknowledge(&acknowledged, 2).await.unwrap();
    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 3).await;
    assert!(
        matches!(refused, Err(ArchiveError::Unreconciled { ref part, .. }) if *part == acknowledged.name),
        "{:?}",
        refused.err()
    );
}

#[tokio::test]
async fn an_archive_the_ledger_does_not_account_for_stops_the_chain_before_it_starts() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();

    let mut empty = MemoryLedger::default();
    let refused = Recovery::find(memory.stores.clone(), &mut empty, 0, 2).await;
    assert!(
        matches!(refused, Err(ArchiveError::LedgerBehind(_))),
        "{:?}",
        refused.err()
    );
    assert!(names(&memory.stores.staging, "staging").await.is_empty());

    let mut later = MemoryLedger::default();
    let start = ChainStart {
        shard: 0,
        day: day("2026-12-25"),
        genesis: Hash::ZERO,
    };
    later.start_chain(start, 2).await.unwrap();
    let refused = Recovery::find(memory.stores.clone(), &mut later, 0, 2).await;
    assert!(matches!(refused, Err(ArchiveError::LedgerBehind(_))));

    let objects_only = crate::common::memory();
    let name = Path::from("days/0/2026-12-20/00000000000000000001/10-1.jsonl.zst");
    objects_only
        .locked
        .put(&name, bytes::Bytes::new().into())
        .await
        .unwrap();
    let mut fresh = MemoryLedger::default();
    let refused = Recovery::find(objects_only.stores.clone(), &mut fresh, 0, 1).await;
    assert!(
        matches!(refused, Err(ArchiveError::LedgerBehind(message)) if message.contains("restore"))
    );
}

#[tokio::test]
async fn a_ledger_restored_to_an_earlier_day_than_the_archive_is_refused() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    let part = archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await;
    ledger
        .acknowledge(&part.unwrap().unwrap(), 1)
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    let mut restored = ledger.snapshot();
    let part = archive
        .append(queued(3..4), at("2026-12-21T10:00:00Z"))
        .await;
    ledger
        .acknowledge(&part.unwrap().unwrap(), 1)
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-22")).await.unwrap();

    let refused = Recovery::find(memory.stores.clone(), &mut restored, 0, 2).await;

    let behind = "committed/0/2026-12-21.json";
    assert!(
        matches!(refused, Err(ArchiveError::LedgerBehind(ref message)) if message.contains(behind)),
        "{:?}",
        refused.err()
    );
    assert!(
        Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_recorded_day_without_its_commit_marker_gets_it_at_the_next_start() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    let marker = "committed/0/2026-12-20.json";
    assert_eq!(names(&memory.stores.locked, "committed").await, [marker]);
    memory.locked.delete(&Path::from(marker)).await.unwrap();

    Recovery::find(memory.stores.clone(), &mut ledger, 0, 2)
        .await
        .unwrap();

    assert_eq!(names(&memory.stores.locked, "committed").await, [marker]);
}

#[tokio::test]
async fn an_acknowledged_part_whose_file_is_missing_stops_the_drain() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    for rows in [1..3, 3..5] {
        let part = archive
            .append(queued(rows), at("2026-12-20T10:00:00Z"))
            .await;
        ledger
            .acknowledge(&part.unwrap().unwrap(), 1)
            .await
            .unwrap();
    }
    let parts = names(&memory.stores.staging, "staging").await;
    memory
        .staging
        .delete(&Path::from(parts[1].as_str()))
        .await
        .unwrap();

    let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2).await;

    assert!(
        matches!(refused, Err(ArchiveError::Unreconciled { ref part, reason, .. }) if *part == parts[1] && reason.contains("missing")),
        "{:?}",
        refused.err()
    );
}

#[tokio::test]
async fn an_acknowledged_day_without_any_staged_file_stops_the_drain() {
    for (day_text, expected) in [("2026-12-20", "missing"), ("2026-12-19", "does not cover")] {
        let memory = memory();
        let mut ledger = memory.ledger.clone();
        resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
        let part = PartAck {
            shard: 0,
            day: day(day_text),
            name: format!("staging/0/{day_text}/00000000000000000001-00000000000000000001.part"),
            outbox: vec![1],
        };
        ledger.acknowledge(&part, 1).await.unwrap();

        let refused = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2).await;

        assert!(
            matches!(refused, Err(ArchiveError::Unreconciled { reason, .. }) if reason.contains(expected)),
            "{day_text}: {:?}",
            refused.err()
        );
    }
}
