//! The backfill loop, on the in-memory store.

use chrono::TimeDelta;
use push_audit::AuditConfig;
use push_audit::record::RecordKind;
use push_domain::audit::{AuditSettings, AuditTx};
use push_domain::{
    ClientMsgId, DeviceId, InMemoryStore, Messaging, NoopNotifier, SendText, Store, SystemClock,
    Tx, UserId,
};

use super::*;

type Core = Messaging<InMemoryStore, SystemClock, NoopNotifier>;

const QUICK: Pace = Pace {
    between: Duration::from_millis(1),
    wait: Duration::from_millis(5),
};

/// A core with audit and the backfill on, and a store with one message sent before.
async fn core_with_history(sink_alive: bool) -> (Arc<Core>, InMemoryStore) {
    core_with_bound(sink_alive, 1_000_000).await
}

async fn core_with_bound(sink_alive: bool, bound: i64) -> (Arc<Core>, InMemoryStore) {
    let store = InMemoryStore::new();
    let plain = Messaging::new(store.clone(), SystemClock, NoopNotifier);
    let (alice, bob, device) = (UserId::new(), UserId::new(), DeviceId::new());
    for user in [alice, bob] {
        plain.register_user(user).await.unwrap();
    }
    plain.register_device(device, alice).await.unwrap();
    plain.contact_request(alice, bob).await.unwrap();
    plain.contact_accept(bob, alice).await.unwrap();
    let chat = plain.open_direct(alice, bob).await.unwrap();
    let text = SendText {
        sender: alice,
        device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        body: b"old".to_vec(),
        client_ts: None,
    };
    plain.send_text(text.clone()).await.unwrap();
    let config = AuditConfig {
        enabled: true,
        backfill: true,
        buffer: push_audit::Buffer { max_records: bound },
        ..AuditConfig::default()
    };
    if sink_alive {
        let mut tx = store.begin().await.unwrap();
        tx.set_audit_heartbeat(Some(chrono::Utc::now() + TimeDelta::seconds(600)));
        tx.commit().await.unwrap();
    }
    let core = Messaging::new(store.clone(), SystemClock, NoopNotifier)
        .with_audit(AuditSettings::new(config));
    // A live message makes the conversation recorded, and tells its members.
    let live = SendText {
        client_msg_id: ClientMsgId::new(),
        body: b"live".to_vec(),
        ..text
    };
    core.send_text(live).await.unwrap();
    (Arc::new(core), store)
}

async fn queued_kinds(store: &InMemoryStore) -> Vec<RecordKind> {
    let mut tx = store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 100).await.unwrap();
    tx.rollback().await.unwrap();
    rows.iter().map(|row| row.record.body.kind()).collect()
}

/// Whether the backfill began.
async fn started(store: &InMemoryStore) -> bool {
    queued_kinds(store)
        .await
        .contains(&RecordKind::BackfillStarted)
}

#[tokio::test]
async fn the_loop_backfills_once_and_ends() {
    let (core, store) = core_with_history(true).await;

    let run = backfill(Arc::clone(&core), QUICK, CancellationToken::new());
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the loop ends when nothing is left");

    let kinds = queued_kinds(&store).await;
    assert!(kinds.contains(&RecordKind::MessageBackfilled), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&RecordKind::BackfillFinished));
    let again = backfill(core, QUICK, CancellationToken::new());
    tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .unwrap();
    assert_eq!(queued_kinds(&store).await.len(), kinds.len(), "once ever");
}

#[tokio::test]
async fn start_runs_the_loop_only_where_the_backfill_is_on() {
    let (core, store) = core_with_history(true).await;
    let plain = Arc::new(Messaging::new(store.clone(), SystemClock, NoopNotifier));
    let shutdown = CancellationToken::new();

    start(&plain, &shutdown);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!started(&store).await, "audit is off here");

    start(&core, &shutdown);
    for _ in 0..200 {
        if queued_kinds(&store).await.last() == Some(&RecordKind::BackfillFinished) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        queued_kinds(&store).await.last(),
        Some(&RecordKind::BackfillFinished)
    );
    shutdown.cancel();
}

#[tokio::test]
async fn the_loop_waits_for_the_sink_and_stops_at_shutdown() {
    let (core, store) = core_with_history(false).await;
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(backfill(core, QUICK, shutdown.clone()));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!running.is_finished(), "it waits");
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("shutdown stops it")
        .unwrap();
    assert!(!started(&store).await, "nothing was started");
}

#[tokio::test]
async fn the_loop_stops_at_once_when_the_bound_is_too_small() {
    let (core, store) = core_with_bound(true, 8).await;

    let run = backfill(core, QUICK, CancellationToken::new());
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the loop gives up instead of waiting for ever");

    let kinds = queued_kinds(&store).await;
    assert!(!kinds.contains(&RecordKind::BackfillStarted), "{kinds:?}");
}
