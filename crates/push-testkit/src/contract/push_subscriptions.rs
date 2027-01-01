//! Push subscriptions: one for each device, one device for each endpoint, and gone with the
//! device, the account or 30 days without renewal.

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{
    DeviceId, DomainError, PASSWORD_RESET_MARGIN, PushKind, PushKinds, PushSubscription,
    PushSubscriptionStore, PushTarget, SessionKinds, Store, Tx, UserId, WhoKey,
};

use super::start;
use crate::{Backend, Case, case_list};

const EVERYTHING: PushKinds = PushKinds {
    calls: true,
    missed_calls: true,
    messages: true,
    sessions: SessionKinds {
        questions: Some(true),
        finished: Some(true),
        messages: Some(true),
        are_known: true,
    },
};

/// A user with one device.
pub(crate) async fn device_of<S: Store>(store: &S, user: UserId) -> DeviceId {
    let device = DeviceId::new();
    let mut tx = store.begin().await.unwrap();
    tx.insert_user(user).await.unwrap();
    assert!(tx.insert_device(device, user).await.unwrap());
    tx.commit().await.unwrap();
    device
}

/// A subscription of `device` at `endpoint`, with a key made of `key`.
pub(crate) fn subscription(
    device: DeviceId,
    user: UserId,
    endpoint: &str,
    key: u8,
) -> PushSubscription {
    PushSubscription {
        device,
        user,
        target: PushTarget {
            endpoint: format!("https://push.example/{endpoint}"),
            p256dh: vec![4; 65],
            auth: vec![7; 16],
        },
        who_key: WhoKey([key; 32]),
        kinds: EVERYTHING,
    }
}

async fn put<S: Store>(store: &S, subscription: &PushSubscription, now: DateTime<Utc>) -> WhoKey {
    store
        .put_push_subscription(subscription.clone(), now)
        .await
        .unwrap()
}

/// The devices of `user` that a call reaches at `now`.
async fn ringing<S: Store>(store: &S, user: UserId, now: DateTime<Utc>) -> Vec<DeviceId> {
    let found = store.push_subscriptions_for(user, PushKind::Call, now);
    let found = found.await.unwrap();
    found.into_iter().map(|found| found.device).collect()
}

async fn a_subscription_is_stored_and_read_back<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let stored = subscription(device, user, "a", 1);

    assert_eq!(
        store.push_subscription(device, user, start()).await,
        Ok(None)
    );
    assert_eq!(put(&store, &stored, start()).await, WhoKey([1; 32]));

    let read = store.push_subscription(device, user, start()).await;
    assert_eq!(read, Ok(Some(stored.clone())));
    let found = store.push_subscriptions_for(user, PushKind::Call, start());
    assert_eq!(found.await, Ok(vec![stored]));
}

async fn a_renewal_keeps_the_key_and_takes_the_new_switches<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    put(&store, &subscription(device, user, "a", 1), start()).await;

    let mut renewed = subscription(device, user, "a", 2);
    renewed.kinds = PushKinds {
        sessions: SessionKinds::chosen(Some(false), Some(false), Some(false)),
        ..PushKinds::default()
    };
    assert_eq!(put(&store, &renewed, start()).await, WhoKey([1; 32]));

    let read = store.push_subscription(device, user, start()).await;
    let read = read.unwrap().unwrap();
    assert_eq!(read.kinds, renewed.kinds);
    assert_eq!(read.who_key, WhoKey([1; 32]));
}

async fn a_changed_target_takes_the_new_key<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let first = subscription(device, user, "a", 1);
    let mut other_public_key = subscription(device, user, "a", 2);
    other_public_key.target.p256dh = vec![5; 65];
    let mut other_secret = subscription(device, user, "a", 3);
    other_secret.target.auth = vec![8; 16];
    let other_endpoint = subscription(device, user, "b", 4);

    for changed in [first, other_public_key, other_secret, other_endpoint] {
        assert_eq!(put(&store, &changed, start()).await, changed.who_key);
        let read = store.push_subscription(device, user, start()).await;
        assert_eq!(read, Ok(Some(changed)));
    }
    assert_eq!(ringing(&store, user, start()).await, vec![device]);
}

async fn an_endpoint_moves_to_the_newest_device<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (former, newest) = (UserId::new(), UserId::new());
    let old_device = device_of(&store, former).await;
    let new_device = device_of(&store, newest).await;
    put(&store, &subscription(old_device, former, "a", 1), start()).await;

    let moved = subscription(new_device, newest, "a", 2);
    assert_eq!(put(&store, &moved, start()).await, WhoKey([2; 32]));

    assert!(ringing(&store, former, start()).await.is_empty());
    assert_eq!(ringing(&store, newest, start()).await, vec![new_device]);
}

async fn only_the_wanted_kinds_are_listed<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let nothing = PushKinds {
        sessions: SessionKinds::chosen(Some(false), Some(false), Some(false)),
        ..PushKinds::default()
    };
    let wanted = [
        (
            PushKind::Call,
            PushKinds {
                calls: true,
                ..nothing
            },
        ),
        (
            PushKind::MissedCall,
            PushKinds {
                missed_calls: true,
                ..nothing
            },
        ),
        (
            PushKind::Message,
            PushKinds {
                messages: true,
                ..nothing
            },
        ),
    ];
    let of_sessions = [
        (PushKind::SessionQuestion, [true, false, false]),
        (PushKind::SessionFinished, [false, true, false]),
        (PushKind::SessionMessage, [false, false, true]),
    ]
    .map(|(kind, [questions, finished, messages])| {
        let sessions = SessionKinds::chosen(Some(questions), Some(finished), Some(messages));
        (
            kind,
            PushKinds {
                sessions,
                ..nothing
            },
        )
    });
    let wanted = [wanted, of_sessions].concat();
    let mut stored = Vec::new();
    for (kind, kinds) in wanted {
        let device = device_of(&store, user).await;
        let mut one = subscription(device, user, &format!("{kind:?}"), 1);
        one.kinds = kinds;
        put(&store, &one, start()).await;
        stored.push((kind, one));
    }

    for (kind, one) in stored {
        let found = store.push_subscriptions_for(user, kind, start()).await;
        assert_eq!(found, Ok(vec![one]), "{kind:?}");
    }
}

/// Renews the subscription of `device` with these switches, and reads what is stored then.
async fn renew<S: Store>(
    store: &S,
    (device, user): (DeviceId, UserId),
    messages: bool,
    sessions: SessionKinds,
) -> PushKinds {
    let mut one = subscription(device, user, "a", 1);
    one.kinds = PushKinds {
        messages,
        sessions,
        ..PushKinds::default()
    };
    put(store, &one, start()).await;
    let read = store.push_subscription(device, user, start()).await;
    read.unwrap().unwrap().kinds
}

async fn without_a_choice_sessions_go_by_the_messages<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let own = (device_of(&store, user).await, user);

    for messages in [true, false] {
        let read = renew(&store, own, messages, SessionKinds::default()).await;

        assert!(!read.sessions.are_known);
        for (kind, wanted) in [
            (PushKind::SessionQuestion, messages),
            (PushKind::SessionFinished, messages),
            (PushKind::SessionMessage, false),
        ] {
            assert_eq!(read.include(kind), wanted, "{kind:?}");
            let found = store.push_subscriptions_for(user, kind, start()).await;
            assert_eq!(found.unwrap().len(), usize::from(wanted), "{kind:?}");
        }
    }
}

async fn a_renewal_without_choices_keeps_the_stored_ones<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let own = (device_of(&store, user).await, user);
    let chosen = SessionKinds::chosen(Some(false), Some(true), Some(true));
    assert_eq!(renew(&store, own, true, chosen).await.sessions, chosen);

    let by_an_old_app = renew(&store, own, false, SessionKinds::default()).await;

    let kept = SessionKinds {
        are_known: false,
        ..chosen
    };
    assert_eq!(by_an_old_app.sessions, kept);
    let one_choice = SessionKinds::chosen(None, Some(false), None);
    let changed = renew(&store, own, false, one_choice).await.sessions;
    let expected = SessionKinds::chosen(Some(false), Some(false), Some(true));
    assert_eq!(changed, expected);
}

async fn a_device_that_is_not_the_users_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (user, stranger) = (UserId::new(), UserId::new());
    let device = device_of(&store, user).await;
    device_of(&store, stranger).await;
    let refused =
        |device, user| store.put_push_subscription(subscription(device, user, "a", 1), start());

    assert_eq!(
        refused(DeviceId::new(), user).await,
        Err(DomainError::DeviceNotKnownYet)
    );
    assert_eq!(
        refused(device, stranger).await,
        Err(DomainError::UnknownDevice)
    );

    put(&store, &subscription(device, user, "a", 1), start()).await;
    let read = store.push_subscription(device, stranger, start()).await;
    assert_eq!(read, Ok(None));
    let deleted = store.delete_push_subscription(device, stranger).await;
    assert_eq!(deleted, Ok(()));
    assert_eq!(ringing(&store, user, start()).await, vec![device]);
}

async fn a_refused_device_takes_no_endpoint_from_another<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    put(&store, &subscription(device, user, "a", 1), start()).await;

    let unknown = subscription(DeviceId::new(), user, "a", 2);
    let refused = store.put_push_subscription(unknown, start()).await;

    assert_eq!(refused, Err(DomainError::DeviceNotKnownYet));
    assert_eq!(ringing(&store, user, start()).await, vec![device]);
}

async fn deleting_is_repeatable<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    put(&store, &subscription(device, user, "a", 1), start()).await;

    for _ in 0..2 {
        let deleted = store.delete_push_subscription(device, user).await;
        assert_eq!(deleted, Ok(()));
        assert!(ringing(&store, user, start()).await.is_empty());
    }
}

/// A later purge finds nothing: the row itself is gone, not only hidden.
async fn assert_no_row_left<S: Store>(store: &S) {
    let much_later = start() + TimeDelta::days(365);
    assert_eq!(store.purge_push_subscriptions(much_later).await, Ok(0));
}

async fn revoking_a_device_deletes_its_subscription<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let stored = subscription(device, user, "a", 1);
    put(&store, &stored, start()).await;

    let mut tx = store.begin().await.unwrap();
    tx.revoke_device(device).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        store.push_subscription(device, user, start()).await,
        Ok(None)
    );
    assert!(ringing(&store, user, start()).await.is_empty());
    assert_eq!(
        store.put_push_subscription(stored, start()).await,
        Err(DomainError::UnknownDevice)
    );
    assert_no_row_left(&store).await;
}

async fn deleting_an_account_deletes_its_subscriptions<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let stored = subscription(device, user, "a", 1);
    put(&store, &stored, start()).await;

    let mut tx = store.begin().await.unwrap();
    tx.mark_user_deleted(user, start()).await.unwrap();
    tx.commit().await.unwrap();

    assert!(ringing(&store, user, start()).await.is_empty());
    assert_eq!(
        store.put_push_subscription(stored, start()).await,
        Err(DomainError::UnknownDevice)
    );
    assert_no_row_left(&store).await;
}

/// A push service said that an address is gone. The browser may have a new one by then.
async fn a_dead_endpoint_takes_only_its_own_subscription<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let other = device_of(&store, user).await;
    put(&store, &subscription(device, user, "new", 1), start()).await;
    put(&store, &subscription(other, user, "other", 1), start()).await;
    let address = |name| subscription(device, user, name, 1).target.endpoint;

    for unknown in ["old", "other"] {
        let deleted = store.delete_push_endpoint(device, &address(unknown)).await;
        assert_eq!(deleted, Ok(()));
        assert_eq!(ringing(&store, user, start()).await.len(), 2, "{unknown}");
    }
    for _ in 0..2 {
        let deleted = store.delete_push_endpoint(device, &address("new")).await;
        assert_eq!(deleted, Ok(()));
        assert_eq!(ringing(&store, user, start()).await, vec![other]);
    }
}

async fn reset_password<S: Store>(store: &S, user: UserId, at: DateTime<Utc>) {
    let mut tx = store.begin().await.unwrap();
    tx.lock_users(&[user]).await.unwrap();
    tx.record_password_reset(user, at).await.unwrap();
    tx.commit().await.unwrap();
}

/// Whoever had the old password may have stored an address of their own. The word of a reset can
/// come late, after the user has signed in and subscribed again, and it can come twice.
async fn a_password_reset_deletes_what_was_stored_before_it<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (user, other) = (UserId::new(), UserId::new());
    let reset = start() + TimeDelta::hours(1);
    let under_way = reset + PASSWORD_RESET_MARGIN;
    let signed_in_again = under_way + TimeDelta::seconds(1);
    let newest = device_of(&store, user).await;
    for (endpoint, renewed_at) in [("a", start()), ("b", reset), ("c", under_way)] {
        let device = device_of(&store, user).await;
        put(&store, &subscription(device, user, endpoint, 1), renewed_at).await;
    }
    let good = subscription(newest, user, "d", 1);
    put(&store, &good, signed_in_again).await;
    let others = device_of(&store, other).await;
    put(&store, &subscription(others, other, "e", 1), start()).await;

    for at in [reset, reset, start()] {
        reset_password(&store, user, at).await;

        assert_eq!(ringing(&store, user, signed_in_again).await, vec![newest]);
        assert_eq!(ringing(&store, other, signed_in_again).await, vec![others]);
    }
    let much_later = start() + TimeDelta::days(365);
    assert_eq!(store.purge_push_subscriptions(much_later).await, Ok(2));
}

/// A request that was allowed before the reset can arrive after it. The answer is retryable,
/// because the user may also have signed in again very fast.
async fn a_password_reset_refuses_what_was_under_way<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let device = device_of(&store, user).await;
    let new = subscription(device, user, "a", 1);
    reset_password(&store, user, start()).await;
    let under_way = start() + PASSWORD_RESET_MARGIN;

    for now in [start() - TimeDelta::seconds(1), start(), under_way] {
        let refused = store.put_push_subscription(new.clone(), now).await;
        assert_eq!(refused, Err(DomainError::DeviceNotKnownYet));
    }
    assert_no_row_left(&store).await;
    put(&store, &new, under_way + TimeDelta::milliseconds(1)).await;
}

async fn thirty_days_without_renewal_end_a_subscription<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let user = UserId::new();
    let forgotten = device_of(&store, user).await;
    let renewed = device_of(&store, user).await;
    put(&store, &subscription(forgotten, user, "a", 1), start()).await;
    put(&store, &subscription(renewed, user, "b", 2), start()).await;
    let end = start() + TimeDelta::days(30);
    let before = end - TimeDelta::seconds(1);
    put(&store, &subscription(renewed, user, "b", 2), before).await;

    assert_eq!(ringing(&store, user, before).await.len(), 2);
    assert_eq!(store.purge_push_subscriptions(before).await, Ok(0));

    assert_eq!(ringing(&store, user, end).await, vec![renewed]);
    let read = store.push_subscription(forgotten, user, end).await;
    assert_eq!(read, Ok(None));
    assert_eq!(store.purge_push_subscriptions(end).await, Ok(1));
    assert_eq!(store.purge_push_subscriptions(end).await, Ok(0));
    assert_eq!(ringing(&store, user, end).await, vec![renewed]);
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_subscription_is_stored_and_read_back,
        a_renewal_keeps_the_key_and_takes_the_new_switches,
        a_changed_target_takes_the_new_key,
        an_endpoint_moves_to_the_newest_device,
        only_the_wanted_kinds_are_listed,
        without_a_choice_sessions_go_by_the_messages,
        a_renewal_without_choices_keeps_the_stored_ones,
        a_device_that_is_not_the_users_is_refused,
        a_refused_device_takes_no_endpoint_from_another,
        deleting_is_repeatable,
        revoking_a_device_deletes_its_subscription,
        deleting_an_account_deletes_its_subscriptions,
        a_dead_endpoint_takes_only_its_own_subscription,
        a_password_reset_deletes_what_was_stored_before_it,
        a_password_reset_refuses_what_was_under_way,
        thirty_days_without_renewal_end_a_subscription,
    ]
}
