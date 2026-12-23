//! Deletes the push subscriptions that no device renewed for 30 days.

use std::time::Duration;

use push_domain::{Clock, PushSubscriptionStore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// How often the service looks for expired subscriptions.
const PURGE_EVERY: Duration = Duration::from_secs(60 * 60);

/// Runs the purge among the service's `servers`.
pub(crate) fn spawn_push_retention<E: Send + 'static>(
    servers: &mut JoinSet<Result<(), E>>,
    store: impl PushSubscriptionStore + 'static,
    clock: impl Clock + 'static,
    shutdown: CancellationToken,
) {
    servers.spawn(async move {
        run_push_retention(store, clock, PURGE_EVERY, shutdown).await;
        Ok(())
    });
}

/// Purges `every` so often (the first run at once) until `shutdown`. It runs with web push off too,
/// so subscriptions do not outlive a feature that was switched off.
async fn run_push_retention(
    store: impl PushSubscriptionStore,
    clock: impl Clock,
    every: Duration,
    shutdown: CancellationToken,
) {
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = interval.tick() => {}
        }
        match store.purge_push_subscriptions(clock.now()).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "expired push subscriptions deleted"),
            Err(error) => {
                tracing::warn!(%error, "the push subscription purge failed; it runs again later");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use chrono::{DateTime, TimeDelta, Utc};
    use push_domain::{
        DeviceId, DomainError, DomainResult, InMemoryStore, ManualClock, PushKind, PushKinds,
        PushSubscription, PushTarget, Store, Tx, UserId, WhoKey,
    };

    use super::*;

    const OFTEN: Duration = Duration::from_millis(10);

    fn user() -> UserId {
        UserId(uuid::Uuid::from_u128(1))
    }

    async fn is_subscribed(store: &InMemoryStore, now: DateTime<Utc>) -> bool {
        let found = store.push_subscriptions_for(user(), PushKind::Call, now);
        !found.await.unwrap().is_empty()
    }

    async fn subscribed_store(now: DateTime<Utc>) -> InMemoryStore {
        let store = InMemoryStore::new();
        let (user, device) = (user(), DeviceId::new());
        let mut tx = store.begin().await.unwrap();
        tx.insert_user(user).await.unwrap();
        tx.insert_device(device, user).await.unwrap();
        tx.commit().await.unwrap();
        let subscription = PushSubscription {
            device,
            user,
            target: PushTarget {
                endpoint: "https://push.example/a".to_owned(),
                p256dh: vec![4; 65],
                auth: vec![1; 16],
            },
            who_key: WhoKey([2; 32]),
            kinds: PushKinds {
                calls: true,
                ..PushKinds::default()
            },
        };
        store
            .put_push_subscription(subscription, now)
            .await
            .unwrap();
        store
    }

    #[tokio::test]
    async fn it_deletes_what_expired_and_stops_at_shutdown() {
        let start = Utc::now();
        let store = subscribed_store(start).await;
        let clock = Arc::new(ManualClock::new(start));
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(run_push_retention(
            store.clone(),
            Arc::clone(&clock),
            OFTEN,
            shutdown.clone(),
        ));
        tokio::time::sleep(OFTEN * 5).await;
        assert!(is_subscribed(&store, start).await);

        clock.advance(TimeDelta::days(30));

        // Read at the time of the start, when nothing had expired: only a deletion hides it.
        while is_subscribed(&store, start).await {
            tokio::time::sleep(OFTEN).await;
        }
        shutdown.cancel();
        task.await.unwrap();
    }

    /// Counts the purges, which all fail.
    #[derive(Clone, Default)]
    struct Failing(Arc<AtomicU32>);

    #[async_trait::async_trait]
    impl PushSubscriptionStore for Failing {
        async fn put_push_subscription(
            &self,
            subscription: PushSubscription,
            _: DateTime<Utc>,
        ) -> DomainResult<WhoKey> {
            Ok(subscription.who_key)
        }
        async fn push_subscription(
            &self,
            _: DeviceId,
            _: UserId,
            _: DateTime<Utc>,
        ) -> DomainResult<Option<PushSubscription>> {
            Ok(None)
        }
        async fn delete_push_subscription(&self, _: DeviceId, _: UserId) -> DomainResult<()> {
            Ok(())
        }
        async fn delete_push_endpoint(&self, _: DeviceId, _: &str) -> DomainResult<()> {
            Ok(())
        }
        async fn push_subscriptions_for(
            &self,
            _: UserId,
            _: PushKind,
            _: DateTime<Utc>,
        ) -> DomainResult<Vec<PushSubscription>> {
            Ok(Vec::new())
        }
        async fn purge_push_subscriptions(&self, _: DateTime<Utc>) -> DomainResult<u64> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(DomainError::Conflict)
        }
    }

    #[tokio::test]
    async fn a_failed_purge_runs_again() {
        let store = Failing::default();
        let shutdown = CancellationToken::new();
        let clock = ManualClock::new(Utc::now());
        let task = tokio::spawn(run_push_retention(
            store.clone(),
            clock,
            OFTEN,
            shutdown.clone(),
        ));

        while store.0.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(OFTEN).await;
        }

        shutdown.cancel();
        task.await.unwrap();
    }
}
