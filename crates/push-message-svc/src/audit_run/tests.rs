//! The watch of a run with audit off and the preparation of a run, on the in-memory store.

use std::time::Duration;

use push_audit::AuditConfig;
use push_domain::audit::{AuditSettings, AuditTx, OffCheck};
use push_domain::{
    ConversationId, InMemoryStore, Messaging, NoopNotifier, Store, SystemClock, Tx, UserId,
};

use super::*;

type Core = Messaging<InMemoryStore, SystemClock, NoopNotifier>;

const QUICK: Watch = Watch {
    every: Duration::from_millis(20),
    during: Duration::from_secs(10),
};

fn core(store: &InMemoryStore, enabled: bool) -> Core {
    let config = AuditConfig {
        enabled,
        ..AuditConfig::default()
    };
    Messaging::new(store.clone(), SystemClock, NoopNotifier).with_audit(AuditSettings::new(config))
}

/// A direct chat of two new contacts, recorded when `core` has audit on.
async fn chat(core: &Core) -> ConversationId {
    let (alice, bob) = (UserId::new(), UserId::new());
    for user in [alice, bob] {
        core.register_user(user).await.unwrap();
    }
    core.contact_request(alice, bob).await.unwrap();
    core.contact_accept(bob, alice).await.unwrap();
    core.open_direct(alice, bob).await.unwrap()
}

async fn recorded(store: &InMemoryStore, chat: ConversationId) -> bool {
    let mut tx = store.begin().await.unwrap();
    let state = tx.audit_recording(chat).await.unwrap();
    tx.rollback().await.unwrap();
    state.is_some_and(|state| state.recorded)
}

/// Waits up to two seconds for `chat` to be stored as not recorded.
async fn swept(store: &InMemoryStore, chat: ConversationId) -> bool {
    for _ in 0..200 {
        if !recorded(store, chat).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn a_watch_sweeps_what_an_older_replica_records_within_its_window() {
    let store = InMemoryStore::new();
    let on = core(&store, true);
    on.register_audit_on().await.unwrap();
    let first = chat(&on).await;
    let watching = tokio::spawn(watch(core(&store, false), QUICK));
    assert!(swept(&store, first).await, "swept at startup");
    let later = chat(&on).await;
    assert!(recorded(&store, later).await);
    assert!(swept(&store, later).await, "swept within the window");
    watching.abort();
}

/// A replica restarts with audit on during the watch and records: the watch leaves it while
/// that run is the latest, and sweeps it once a later run with audit off claims it.
#[tokio::test]
async fn a_watch_skips_a_newer_run_with_audit_on_and_resumes_after_it() {
    let store = InMemoryStore::new();
    let on = core(&store, true);
    on.register_audit_on().await.unwrap();
    let watching = tokio::spawn(watch(core(&store, false), QUICK));
    tokio::time::sleep(Duration::from_millis(100)).await;
    on.register_audit_on().await.unwrap();
    let restarted = chat(&on).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!watching.is_finished(), "the watch goes on");
    assert!(
        recorded(&store, restarted).await,
        "the newer run with audit on keeps it"
    );

    let later = core(&store, false).check_audit_off(None).await.unwrap();
    assert!(
        matches!(later, OffCheck::Sweep(_)),
        "a later run with audit off claims it"
    );
    assert!(swept(&store, restarted).await, "the watch sweeps it");
    watching.abort();
}

#[tokio::test]
async fn a_watch_ends_at_once_where_audit_was_never_on_and_after_its_window() {
    let store = InMemoryStore::new();
    watch(core(&store, false), QUICK).await;
    let on = core(&store, true);
    on.register_audit_on().await.unwrap();
    let brief = Watch {
        every: Duration::from_millis(10),
        during: Duration::from_millis(50),
    };
    tokio::time::timeout(Duration::from_secs(2), watch(core(&store, false), brief))
        .await
        .expect("the window ends the watch");
}

#[tokio::test]
async fn only_a_run_with_audit_on_registers_a_generation_before_it_serves() {
    let store = InMemoryStore::new();
    prepare(&core(&store, false)).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.audit_run().await.unwrap(), None);
    tx.rollback().await.unwrap();
    prepare(&core(&store, true)).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let run = tx.audit_run().await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    assert!(run.enabled && run.generation == 1);
}
