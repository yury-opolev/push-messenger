//! The finalize that streams a day: objects are built from the staged parts one at a time,
//! within a size bound, and a part that changed after it was read is refused.

use object_store::path::Path;
use object_store::{ObjectStoreExt, PutPayload};
use push_audit::Segment;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::objects::{OBJECT_TEXT_BYTES, Source};
use push_audit_svc::archive::sealed::{Identity, ObjectKind, seal};
use push_audit_svc::archive::staging;

use push_audit_svc::archive::Queued;

use crate::common::{Memory, at, day, memory, queued, record, resume};

fn today() -> Segment {
    Segment {
        day: day("2026-12-20"),
        shard: 0,
    }
}

/// Stages one part at each of `times` on 2026-12-20, three records each.
async fn staged(times: &[&str]) -> Memory {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    for (index, time) in times.iter().enumerate() {
        let first = i64::try_from(index * 3 + 1).unwrap();
        archive
            .append(queued(first..first + 3), at(time))
            .await
            .unwrap();
    }
    memory
}

/// The names of the objects that the staged parts of today become, within `object_bytes`.
async fn objects(memory: &Memory, object_bytes: usize) -> Vec<String> {
    let parts = staging::read(&memory.stores, today()).await.unwrap();
    let source = Source {
        stores: &memory.stores,
        segment: today(),
        generation: 1,
        parts: &parts,
        object_bytes,
    };
    let mut objects = source.objects();
    let mut names = Vec::new();
    while let Some(object) = objects.next().await.unwrap() {
        assert_eq!(object.text.lines().count() % 3, 0, "whole parts only");
        names.push(object.name.rsplit('/').next().unwrap().to_string());
    }
    names
}

#[tokio::test]
async fn parts_of_one_hour_share_an_object_until_it_passes_the_bound() {
    let memory = staged(&[
        "2026-12-20T10:00:00Z",
        "2026-12-20T10:20:00Z",
        "2026-12-20T10:40:00Z",
        "2026-12-20T11:00:00Z",
    ])
    .await;

    assert_eq!(
        objects(&memory, OBJECT_TEXT_BYTES).await,
        [
            "10-00000000000000000001.jsonl.zst",
            "11-00000000000000000010.jsonl.zst"
        ]
    );
    assert_eq!(
        objects(&memory, 1).await,
        [
            "10-00000000000000000001.jsonl.zst",
            "10-00000000000000000004.jsonl.zst",
            "10-00000000000000000007.jsonl.zst",
            "11-00000000000000000010.jsonl.zst"
        ]
    );
}

#[tokio::test]
async fn a_part_that_changed_after_it_was_read_is_refused() {
    let memory = staged(&["2026-12-20T10:00:00Z"]).await;
    let parts = staging::read(&memory.stores, today()).await.unwrap();
    let part = &parts[0];
    let text = staging::text(&memory.stores, today(), part).await.unwrap();
    let identity = Identity {
        name: part.name.clone(),
        kind: ObjectKind::Part,
        day: today().day,
        shard: 0,
        generation: part.generation,
    };
    // The same records and rows, sealed again: only the fingerprint tells it apart.
    let resealed = seal(
        memory.stores.keys.as_ref(),
        &text,
        identity,
        part.outbox.clone(),
    );

    let replaced = PutPayload::from(resealed.await.unwrap());
    let location = Path::from(part.name.as_str());
    memory.staging.put(&location, replaced).await.unwrap();

    let refused = staging::text(&memory.stores, today(), part).await;
    assert!(
        matches!(&refused, Err(ArchiveError::Invalid(reason)) if reason.contains("changed")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_staged_part_keeps_metadata_of_one_size_whatever_its_records_hold() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    for (id, size) in [(1, 10), (2, 100_000)] {
        let mut large = record(1);
        large.config_version = "v".repeat(size);
        let batch = vec![Queued { id, record: large }];
        archive
            .append(batch, at("2026-12-20T10:00:00Z"))
            .await
            .unwrap();
    }

    let parts = staging::read(&memory.stores, today()).await.unwrap();

    // What a part keeps: its fixed fields, its name and one outbox id for each record.
    let kept: Vec<usize> = parts
        .iter()
        .map(|part| {
            std::mem::size_of_val(part) + part.name.len() + std::mem::size_of_val(&*part.outbox)
        })
        .collect();
    assert_eq!(kept[0], kept[1], "{parts:?}");
    assert!(kept[1] < 1000);
    let text = staging::text(&memory.stores, today(), &parts[1])
        .await
        .unwrap();
    assert!(text.len() > 100_000);
}
