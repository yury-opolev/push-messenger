//! Storing a push subscription while the device is revoked, the account is deleted or another
//! device stores the same endpoint.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{
    Clock, DeviceId, DomainError, DomainResult, PushKind, PushSubscriptionStore, Store, Tx, UserId,
    WhoKey,
};
use tokio::task::{JoinHandle, JoinSet};

use crate::contract::push_subscriptions::{device_of, subscription};
use crate::{Backend, Case, World, case_list};

fn now() -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::days(20_000)
}

/// Stores a subscription in a task of its own, which gets time to reach the lock it waits for.
async fn waiting_put<S: Store + Clone + 'static>(
    store: &S,
    device: DeviceId,
    user: UserId,
) -> JoinHandle<DomainResult<WhoKey>> {
    let store = store.clone();
    let put = tokio::spawn(async move {
        let new = subscription(device, user, "a", 1);
        store.put_push_subscription(new, now()).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!put.is_finished(), "it waits for the open transaction");
    put
}

async fn assert_no_subscription<S: Store>(store: &S) {
    let much_later = now() + TimeDelta::days(365);
    assert_eq!(store.purge_push_subscriptions(much_later).await, Ok(0));
}

async fn a_put_that_waits_for_a_revocation_stores_nothing<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let mut revocation = store.begin().await.unwrap();
    revocation.revoke_device(device).await.unwrap();

    let put = waiting_put(&store, device, user).await;
    revocation.commit().await.unwrap();

    assert_eq!(put.await.unwrap(), Err(DomainError::UnknownDevice));
    assert_no_subscription(&store).await;
}

async fn a_put_that_waits_for_a_deletion_stores_nothing<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let mut deletion = store.begin().await.unwrap();
    deletion.lock_users(&[user]).await.unwrap();
    deletion.mark_user_deleted(user, now()).await.unwrap();

    let put = waiting_put(&store, device, user).await;
    deletion.commit().await.unwrap();

    assert_eq!(put.await.unwrap(), Err(DomainError::UnknownDevice));
    assert_no_subscription(&store).await;
}

/// The request was allowed with the old password, so it must not outlive the reset.
async fn a_put_that_waits_for_a_password_reset_stores_nothing<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let mut reset = store.begin().await.unwrap();
    reset.lock_users(&[user]).await.unwrap();
    reset.record_password_reset(user, now()).await.unwrap();

    let put = waiting_put(&store, device, user).await;
    reset.commit().await.unwrap();

    assert_eq!(put.await.unwrap(), Err(DomainError::DeviceNotKnownYet));
    assert_no_subscription(&store).await;
}

/// A put that holds the lock is finished before the reset looks for rows.
async fn a_password_reset_waits_for_the_lock_of_the_user<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    let alice = world.person().await;
    let mut open = world.store.begin().await.unwrap();
    open.lock_users(&[alice.user]).await.unwrap();

    let resetting = Arc::clone(&world);
    let reset_at = world.clock.now();
    let reset = tokio::spawn(async move {
        resetting
            .svc
            .password_reset(alice.user, Some(reset_at))
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!reset.is_finished(), "it waits for the lock of the user");
    open.rollback().await.unwrap();

    reset.await.unwrap().unwrap();
}

/// Many rounds, since each one decides at random who comes first. A revocation that ran beside
/// a put leaves no row, whichever won.
async fn a_revocation_beside_a_put_leaves_no_row<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    for _ in 0..30 {
        let device = device_of(&store, user).await;
        let (putting, revoking) = (store.clone(), store.clone());
        let put = tokio::spawn(async move {
            let new = subscription(device, user, "a", 1);
            putting.put_push_subscription(new, now()).await
        });
        let revoke = tokio::spawn(async move {
            let mut tx = revoking.begin().await.unwrap();
            tx.revoke_device(device).await.unwrap();
            tx.commit().await.unwrap();
        });
        let stored = put.await.unwrap();
        revoke.await.unwrap();
        assert!(matches!(stored, Ok(_) | Err(DomainError::UnknownDevice)));
        assert_no_subscription(&store).await;
    }
}

async fn one_of_many_devices_gets_the_endpoint<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let mut puts = JoinSet::new();
    for key in 0..6 {
        let owner = UserId::new();
        let device = device_of(&store, owner).await;
        let store = store.clone();
        puts.spawn(async move {
            let new = subscription(device, owner, "a", key);
            store.put_push_subscription(new, now()).await.map(|_| owner)
        });
    }
    let owners = puts.join_all().await;

    let mut subscribed = 0;
    for owner in owners {
        let found = store.push_subscriptions_for(owner.unwrap(), PushKind::Call, now());
        subscribed += found.await.unwrap().len();
    }
    assert_eq!(subscribed, 1);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_put_that_waits_for_a_revocation_stores_nothing,
        a_put_that_waits_for_a_deletion_stores_nothing,
        a_put_that_waits_for_a_password_reset_stores_nothing,
        a_password_reset_waits_for_the_lock_of_the_user,
        a_revocation_beside_a_put_leaves_no_row,
        one_of_many_devices_gets_the_endpoint,
    ]
}
