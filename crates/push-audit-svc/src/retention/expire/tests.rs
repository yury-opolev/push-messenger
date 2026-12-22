use std::sync::Arc;

use push_audit::Retention;
use push_blob::keys::LocalKeyWrapper;

use super::*;
use crate::erasure::{KeyState, MemoryKeys};
use crate::hot::NoHot;

fn moment(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn month(text: &str) -> Month {
    text.parse().unwrap()
}

fn policy(days: i64, deleted_account_days: i64, legal_hold: bool) -> Policy {
    Policy::new(&Retention {
        days: Some(days),
        deleted_account_days: Some(deleted_account_days),
        legal_hold,
    })
}

fn keys() -> MemoryKeys {
    MemoryKeys::new(Arc::new(LocalKeyWrapper::from_keys([6; 32], None)))
}

const NOW: &str = "2026-12-21T10:00:00Z";

async fn alive(keys: &MemoryKeys, subject: Uuid, text: &str) -> bool {
    let (id, _) = keys.current(subject, month(text)).await.unwrap();
    id.generation == 1
}

#[tokio::test]
async fn the_keys_of_live_accounts_end_with_the_retention_days() {
    let store = keys();
    let (old, young) = (Uuid::from_u128(1), Uuid::from_u128(2));
    store.current(old, month("2025-01")).await.unwrap();
    store.current(young, month("2026-12")).await.unwrap();
    let policy = policy(365, 365, false);
    let targets = Targets {
        policy: &policy,
        keys: Some(&store),
        hot: Some(&NoHot),
    };

    let done = run(&targets, &[], moment(NOW)).await.unwrap();

    assert_eq!(done.key_months, 1);
    assert!(!alive(&store, old, "2025-01").await);
    assert!(alive(&store, young, "2026-12").await);
}

#[tokio::test]
async fn a_deleted_account_loses_every_key_once_its_period_is_over_and_the_old_ones_before() {
    let store = keys();
    let (over, running) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for subject in [over, running] {
        store.current(subject, month("2026-11")).await.unwrap();
        store.current(subject, month("2025-01")).await.unwrap();
    }
    let policy = policy(365, 30, false);
    let deleted = [
        (over, moment("2026-11-01T00:00:00Z")),
        (running, moment("2026-12-15T00:00:00Z")),
    ];
    let targets = Targets {
        policy: &policy,
        keys: Some(&store),
        hot: Some(&NoHot),
    };

    run(&targets, &deleted, moment(NOW)).await.unwrap();

    assert!(!alive(&store, over, "2026-11").await);
    assert!(!alive(&store, over, "2025-01").await);
    assert!(alive(&store, running, "2026-11").await);
    assert!(!alive(&store, running, "2025-01").await);
}

#[tokio::test]
async fn a_deleted_account_with_a_longer_period_is_not_expired_by_the_live_rule() {
    let store = keys();
    let subject = Uuid::from_u128(1);
    let (id, _) = store.current(subject, month("2025-01")).await.unwrap();
    let policy = policy(365, 700, false);
    let deleted = [(subject, moment("2026-12-11T00:00:00Z"))];
    let targets = Targets {
        policy: &policy,
        keys: Some(&store),
        hot: Some(&NoHot),
    };

    let done = run(&targets, &deleted, moment(NOW)).await.unwrap();

    assert_eq!(done.key_months, 0);
    assert!(matches!(store.find(&id).await.unwrap(), KeyState::Live(_)));
}

#[tokio::test]
async fn a_legal_hold_expires_nothing_and_a_service_without_keys_only_expires_hot_rows() {
    let store = keys();
    let subject = Uuid::from_u128(1);
    let (id, _) = store.current(subject, month("2025-01")).await.unwrap();
    let held = policy(365, 30, true);
    let deleted = [(subject, moment("2026-01-01T00:00:00Z"))];

    let with_hold = Targets {
        policy: &held,
        keys: Some(&store),
        hot: Some(&NoHot),
    };
    let without_keys = Targets {
        policy: &policy(365, 30, false),
        keys: None,
        hot: Some(&NoHot),
    };

    assert_eq!(
        run(&with_hold, &deleted, moment(NOW)).await.unwrap(),
        Expired::default()
    );
    assert_eq!(
        run(&without_keys, &deleted, moment(NOW)).await.unwrap(),
        Expired::default()
    );
    assert!(matches!(store.find(&id).await.unwrap(), KeyState::Live(_)));
}
