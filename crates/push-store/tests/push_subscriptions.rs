//! A push subscription whose row was left behind by an older message-svc, on real PostgreSQL
//! (Docker must be running).

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{
    DeviceId, PASSWORD_RESET_MARGIN, PushKind, PushKinds, PushSubscription, PushSubscriptionStore,
    PushTarget, Store, Tx, UserId, WhoKey,
};
use push_store::{PgStore, migrate_database};
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};

/// A person with one subscribed device.
struct Subscribed {
    _container: ContainerAsync<Postgres>,
    pool: PgPool,
    store: PgStore,
    user: UserId,
    device: DeviceId,
    now: DateTime<Utc>,
}

impl Subscribed {
    async fn new() -> Self {
        let container = Postgres::default().with_tag("17-alpine").start();
        let container = container
            .await
            .expect("start Postgres (is Docker running?)");
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        migrate_database(&url).await.expect("migrate");
        let pool = PgPool::connect(&url).await.expect("connect");
        let store = PgStore::new(pool.clone());
        let (user, device) = (UserId::new(), DeviceId::new());
        let mut tx = store.begin().await.unwrap();
        tx.insert_user(user).await.unwrap();
        tx.insert_device(device, user).await.unwrap();
        tx.commit().await.unwrap();
        let now = Utc::now();
        let subscription = PushSubscription {
            device,
            user,
            target: PushTarget {
                endpoint: "https://push.example/a".to_owned(),
                p256dh: vec![4; 65],
                auth: vec![7; 16],
            },
            who_key: WhoKey([1; 32]),
            kinds: PushKinds {
                calls: true,
                ..PushKinds::default()
            },
        };
        store
            .put_push_subscription(subscription, now)
            .await
            .unwrap();
        Self {
            _container: container,
            pool,
            store,
            user,
            device,
            now,
        }
    }

    /// Whether both reads find the subscription. They must agree.
    async fn is_read(&self) -> bool {
        let Self {
            store, user, now, ..
        } = self;
        let listed = store.push_subscriptions_for(*user, PushKind::Call, *now);
        let is_listed = !listed.await.unwrap().is_empty();
        let single = store.push_subscription(self.device, *user, *now);
        assert_eq!(single.await.unwrap().is_some(), is_listed);
        is_listed
    }

    async fn is_stored(&self) -> bool {
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.push_subscription")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        rows == 1
    }
}

/// A release from before migration 0036 marks a revoked device and does not know the table of
/// the subscriptions. It can run beside this one during an update or after a way back.
#[tokio::test]
async fn a_revoked_device_is_not_read_although_its_row_is_there() {
    let subscribed = Subscribed::new().await;
    assert!(subscribed.is_read().await);

    sqlx::query("UPDATE messaging.member_device SET revoked_at = now()")
        .execute(&subscribed.pool)
        .await
        .unwrap();

    assert!(!subscribed.is_read().await);
    assert!(subscribed.is_stored().await);
}

/// Such a release also notes a password reset and leaves the row.
#[tokio::test]
async fn a_subscription_from_before_a_password_reset_is_not_read() {
    let subscribed = Subscribed::new().await;
    let edge = subscribed.now - PASSWORD_RESET_MARGIN;

    for (reset_at, is_read) in [
        (edge - TimeDelta::seconds(1), true),
        (edge + TimeDelta::seconds(1), false),
        (subscribed.now, false),
    ] {
        sqlx::query("UPDATE messaging.known_user SET password_reset_at = $1")
            .bind(reset_at)
            .execute(&subscribed.pool)
            .await
            .unwrap();
        assert_eq!(subscribed.is_read().await, is_read, "{reset_at}");
    }
    assert!(subscribed.is_stored().await);
}
