//! Crypto-shredding: the drain seals payloads before it chains them, and the keys live in the
//! hot database.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use push_audit::Label;
use push_audit::record::system::ConversationRenamed;
use push_audit::record::{Body, Payload, Timestamp};
use push_audit::verify_day;
use push_audit_svc::archive::Queued;
use push_audit_svc::erasure::pg::PgDataKeys;
use push_audit_svc::erasure::{DataKeys, KeyState, MemoryKeys, Month, Sealer};
use push_audit_svc::hot::{HotError, HotLine, HotWriter, LoadedDay};
use push_blob::keys::LocalKeyWrapper;
use uuid::Uuid;

use crate::common::{at, finalized_day, memory, queued, record, resume, staged_lines};
use crate::hot_world::HotWorld;

struct RecordingHot(Mutex<Vec<String>>);

#[async_trait]
impl HotWriter for RecordingHot {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        let texts = lines.iter().map(|line| line.text.clone());
        self.0.lock().unwrap().extend(texts);
        Ok(())
    }

    async fn mark_loaded(&self, _: &LoadedDay) -> Result<(), HotError> {
        Ok(())
    }
}

fn wrapper() -> Arc<LocalKeyWrapper> {
    Arc::new(LocalKeyWrapper::from_keys([9; 32], None))
}

/// A record of a person that renames a conversation to `title`.
fn renamed(subject: u128, title: &str) -> Queued {
    let mut chat = record(subject);
    let title = Some(title.to_string());
    chat.body = Body::Plain(Payload::ConversationRenamed(ConversationRenamed { title }));
    Queued {
        id: i64::try_from(subject).unwrap(),
        record: chat,
    }
}

#[tokio::test]
async fn drained_records_are_sealed_in_the_archive_and_the_hot_store_and_the_day_verifies() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let keys = Arc::new(MemoryKeys::new(wrapper()));
    let hot = Arc::new(RecordingHot(Mutex::new(Vec::new())));
    let now = Timestamp(chrono::Utc::now());
    let today = now.day();
    let archive = resume(&memory.stores, &mut ledger, &today.to_string(), 1).await;
    let mut archive = archive
        .with_sealer(Sealer::new(keys.clone()))
        .with_hot(hot.clone());
    let mut batch = vec![renamed(1, "secret plans"), renamed(2, "other secret")];
    batch.extend(queued(3..4));
    batch.push(Queued {
        id: 4,
        record: record(4),
    });

    archive.append(batch, now).await.unwrap();

    let staged = staged_lines(&memory.stores).await.unwrap();
    assert_eq!(staged.len(), 4);
    assert_eq!(*hot.0.lock().unwrap(), staged);
    assert!(staged[0].contains("\"sealed\"") && staged[1].contains("\"sealed\""));
    assert!(staged.iter().all(|line| !line.contains("secret")));
    assert!(staged[2].contains("\"payload\"") && staged[3].contains("\"payload\""));
    archive
        .roll(&mut ledger, today.next().unwrap())
        .await
        .unwrap();
    let finalized = finalized_day(&memory.stores, &mut ledger, today)
        .await
        .unwrap();
    assert_eq!(verify_day(Default::default(), &finalized).problems, []);
}

#[tokio::test]
async fn a_key_store_that_fails_refuses_the_batch_and_chains_nothing() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let down = Arc::new(PgDataKeys::new(
        &push_store::Connector::from_url("postgres://audit@127.0.0.1:1/push_audit").unwrap(),
        &Default::default(),
        wrapper(),
    ));
    let archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    let mut archive = archive.with_sealer(Sealer::new(down));

    let refused = archive
        .append(vec![renamed(1, "secret")], at("2026-12-20T10:00:00Z"))
        .await;

    assert!(refused.is_err());
    assert!(staged_lines(&memory.stores).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_postgres_key_store_keeps_destroys_and_remembers_keys() {
    let world = HotWorld::new().await;
    let keys = PgDataKeys::new(&world.connector(), &world.roles, wrapper());
    let subject = Uuid::from_u128(7);
    let month: Month = "2026-12".parse().unwrap();
    let reason: Label = "erasure_request".parse().unwrap();

    let (first, key) = keys.current(subject, month).await.unwrap();
    let (again, same) = keys.current(subject, month).await.unwrap();
    let months = keys
        .destroy(subject, month, &BTreeSet::new(), &reason)
        .await
        .unwrap();
    let (next, fresh) = keys.current(subject, month).await.unwrap();

    assert_eq!((first, key.clone()), (again, same));
    assert_eq!(months, [month]);
    assert_eq!(next.generation, 2);
    assert_ne!(*fresh, *key);
    let state = keys.find(&first).await.unwrap();
    assert!(matches!(state, KeyState::Destroyed { ref reason, .. } if reason == "erasure_request"));
    let waiting = keys.unrecorded().await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].months, [month]);
    keys.mark_recorded(subject, &[month]).await.unwrap();
    assert!(keys.unrecorded().await.unwrap().is_empty());
    let restarted = PgDataKeys::new(&world.connector(), &world.roles, wrapper());
    assert!(matches!(
        restarted.find(&next).await.unwrap(),
        KeyState::Live(_)
    ));
}

#[tokio::test]
async fn records_queued_before_an_erasure_are_drained_unreadable() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let keys = Arc::new(MemoryKeys::new(wrapper()));
    let sealer = Sealer::new(keys.clone());
    let now = Timestamp(chrono::Utc::now());
    let archive = resume(&memory.stores, &mut ledger, &now.day().to_string(), 1).await;
    let mut archive = archive.with_sealer(sealer.clone());
    let queued_first = renamed(1, "secret plans");
    sealer.seal(queued_first.record.clone()).await.unwrap();
    let month: Month = "2026-12".parse().unwrap();
    let reason: Label = "erasure_request".parse().unwrap();
    keys.destroy(Uuid::from_u128(1), month, &BTreeSet::new(), &reason)
        .await
        .unwrap();

    archive.append(vec![queued_first], now).await.unwrap();

    let staged = staged_lines(&memory.stores).await.unwrap();
    let chained = push_audit::decode_line(&staged[0]).unwrap();
    let Body::Sealed(sealed) = &chained.record.body else {
        panic!("the record must be sealed");
    };
    let opened = push_audit_svc::erasure::open(sealed, chained.record.id, keys.as_ref())
        .await
        .unwrap();
    assert!(
        matches!(
            opened,
            push_audit_svc::erasure::Opened::Unrecoverable { .. }
        ),
        "{opened:?}"
    );
}

#[tokio::test]
async fn concurrent_makers_of_one_key_agree_and_another_process_destroys_at_once() {
    let world = HotWorld::new().await;
    let keys = Arc::new(PgDataKeys::new(&world.connector(), &world.roles, wrapper()));
    let other = PgDataKeys::new(&world.connector(), &world.roles, wrapper());
    let subject = Uuid::from_u128(5);
    let month: Month = "2026-12".parse().unwrap();

    let made = futures_util::future::join_all((0..6).map(|_| {
        let keys = keys.clone();
        async move { keys.current(subject, month).await.unwrap().0 }
    }))
    .await;
    other
        .destroy(
            subject,
            month,
            &BTreeSet::new(),
            &"erasure_request".parse().unwrap(),
        )
        .await
        .unwrap();
    let seen = keys.find(&made[0]).await.unwrap();
    let late = keys
        .key_for(subject, month, "2026-12-01T00:00:00Z".parse().unwrap())
        .await
        .unwrap();

    assert!(made.iter().all(|id| *id == made[0]));
    assert_eq!(made[0].generation, 1);
    assert!(matches!(seen, KeyState::Destroyed { .. }));
    assert_eq!(
        late.0.generation, 1,
        "a record before the erasure gets the destroyed key id"
    );
}
