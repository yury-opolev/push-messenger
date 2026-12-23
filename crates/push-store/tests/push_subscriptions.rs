//! A push subscription whose row was left behind by an older message-svc, on real PostgreSQL
//! (Docker must be running).

use chrono::Utc;
use push_domain::{
    DeviceId, PushKind, PushKinds, PushSubscription, PushSubscriptionStore, PushTarget, Store, Tx,
    UserId, WhoKey,
};
use push_store::{PgStore, migrate_database};
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

/// A release from before migration 0036 marks a revoked device and does not know the table of
/// the subscriptions. It can run beside this one during an update or after a way back.
#[tokio::test]
async fn a_revoked_device_is_not_read_although_its_row_is_there() {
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
    let listed = || store.push_subscriptions_for(user, PushKind::Call, now);
    assert_eq!(listed().await.unwrap().len(), 1);

    sqlx::query("UPDATE messaging.member_device SET revoked_at = now()")
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(listed().await, Ok(vec![]));
    assert_eq!(store.push_subscription(device, user, now).await, Ok(None));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.push_subscription")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}
