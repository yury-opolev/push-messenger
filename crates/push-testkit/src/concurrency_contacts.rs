//! The sweep of contact requests beside a new request, and refusals at the same moment. They
//! need a store whose transactions run concurrently.

use std::sync::Arc;
use std::time::Duration;

use chrono::TimeDelta;
use push_domain::{ContactRequestLimits, ContactState, DomainError, Store, Tx, UserId};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::{Backend, Case, World, case_list};

/// The sender's row is from an older version, and the request is made again while the sweep
/// runs. The new request writes only the receiver's row, so the sweep must look again.
async fn the_sweep_spares_a_request_made_while_it_runs<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (sender, receiver) = (world.person().await, world.person().await);
    let (from, to) = (sender.user, receiver.user);
    let mut old = world.store.begin().await.unwrap();
    old.put_contact(from, to, ContactState::RequestedOut)
        .await
        .unwrap();
    old.commit().await.unwrap();
    let mut asking = world.store.begin().await.unwrap();
    asking.lock_contact_pair(from, to).await.unwrap();
    asking
        .put_contact(to, from, ContactState::RequestedIn)
        .await
        .unwrap();

    let mut sweep = Box::pin(world.svc.sweep_requests());
    let early = timeout(Duration::from_millis(500), &mut sweep).await;
    assert!(early.is_err(), "it did not wait: {early:?}");
    asking.commit().await.unwrap();

    assert_eq!(sweep.await, Ok(0));
    let kept = world.svc.contact_state(from, to).await;
    assert_eq!(kept, Ok(Some(ContactState::RequestedOut)));
}

async fn refusals_at_the_same_moment_are_all_counted<B: Backend>(backend: &B) {
    let World { svc, .. } = World::new(backend).await;
    let limits = ContactRequestLimits {
        refused_max: 5,
        period: TimeDelta::hours(24),
        pause: TimeDelta::hours(48),
    };
    let svc = Arc::new(svc.with_contact_request_limits(limits));
    let sender = UserId::new();
    svc.register_user(sender).await.unwrap();
    let mut asking = JoinSet::new();
    for _ in 0..5 {
        let svc = Arc::clone(&svc);
        asking.spawn(async move { svc.contact_request(sender, UserId::new()).await });
    }
    for answer in asking.join_all().await {
        assert_eq!(answer, Err(DomainError::ContactUnavailable));
    }
    let until = svc.contact_requests_paused_until(sender).await;
    assert!(until.unwrap().is_some());
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        the_sweep_spares_a_request_made_while_it_runs,
        refusals_at_the_same_moment_are_all_counted,
    ]
}
