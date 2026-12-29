use chrono::TimeDelta;
use push_domain::{ContactRefusalTx, Store, UserId};

use super::{add_users, start};
use crate::{Backend, Case, case_list};

async fn refusals_are_counted_by_sender_and_forgotten_by_age<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (one, other) = (UserId::new(), UserId::new());
    add_users(&store, &[one, other]).await;
    let at = |hours| start() + TimeDelta::hours(hours);
    let mut tx = store.begin().await.unwrap();

    assert_eq!(tx.log_contact_refusal(one, at(0), at(-24)).await, Ok(1));
    assert_eq!(tx.log_contact_refusal(one, at(1), at(-23)).await, Ok(2));
    assert_eq!(tx.log_contact_refusal(other, at(1), at(-23)).await, Ok(1));
    // The one at hour 0 is exactly as old as the period: it no longer counts.
    assert_eq!(tx.log_contact_refusal(one, at(24), at(0)).await, Ok(2));

    tx.prune_contact_refusals(at(1), at(24)).await.unwrap();
    assert_eq!(tx.log_contact_refusal(one, at(25), at(-9)).await, Ok(2));
    assert_eq!(tx.log_contact_refusal(other, at(25), at(-9)).await, Ok(1));
}

async fn a_pause_starts_the_count_again_and_is_pruned_when_it_ended<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    add_users(&store, &[user]).await;
    let (long_ago, later) = (start() - TimeDelta::days(9), start() + TimeDelta::days(2));
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.contact_pause(user).await, Ok(None));
    assert_eq!(tx.log_contact_refusal(user, start(), long_ago).await, Ok(1));

    tx.start_contact_pause(user, start()).await.unwrap();
    tx.start_contact_pause(user, later).await.unwrap();

    assert_eq!(tx.contact_pause(user).await, Ok(Some(later)));
    assert_eq!(tx.log_contact_refusal(user, start(), long_ago).await, Ok(1));
    let before_the_end = later - TimeDelta::seconds(1);
    tx.prune_contact_refusals(long_ago, before_the_end)
        .await
        .unwrap();
    assert_eq!(tx.contact_pause(user).await, Ok(Some(later)));
    tx.prune_contact_refusals(long_ago, later).await.unwrap();
    assert_eq!(tx.contact_pause(user).await, Ok(None));
    tx.start_contact_pause(user, later).await.unwrap();
    assert_eq!(tx.end_contact_pause(user).await, Ok(Some(later)));
    assert_eq!(tx.end_contact_pause(user).await, Ok(None));
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        refusals_are_counted_by_sender_and_forgotten_by_age,
        a_pause_starts_the_count_again_and_is_pruned_when_it_ended,
    ]
}
