//! Migrations 0046 to 0049 while the version before still runs: its statements work, and what it
//! leaves out counts as not known.
//!
//! Starts a Postgres container of its own (Docker must be running) and migrates it up to 0045.

use std::borrow::Cow;

use chrono::Utc;
use push_domain::{
    AttachmentStore, BlockTx, ConversationId, DeviceId, Member, PushKind, PushSubscriptionStore,
    Role, SessionKinds, Store, Tx, UserId,
};
use push_store::{MIGRATOR, PgStore, run_migrations};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use uuid::Uuid;

const AGENT: UserId = UserId(Uuid::from_u128(1));
const PEER: UserId = UserId(Uuid::from_u128(2));
const OTHER: UserId = UserId(Uuid::from_u128(3));
const DEVICE: DeviceId = DeviceId(Uuid::from_u128(5));
const GROUP: ConversationId = ConversationId(Uuid::from_u128(4));

/// The version before blocks `peer` for the agent.
async fn old_block(pool: &PgPool, peer: UserId) {
    sqlx::query(
        "INSERT INTO messaging.contact (owner_id, peer_id, state, sees_peer) \
         VALUES ($1, $2, 4, true) ON CONFLICT (owner_id, peer_id) \
         DO UPDATE SET state = excluded.state, sees_peer = excluded.sees_peer, updated_at = now()",
    )
    .bind(AGENT.0)
    .bind(peer.0)
    .execute(pool)
    .await
    .expect("the statement of the version before");
}

/// The version before stores the agent's membership.
async fn old_member(pool: &PgPool, left_at_seq: Option<i64>) {
    sqlx::query(
        "INSERT INTO messaging.conversation_member \
         (conversation_id, user_id, role, visible_from_seq, left_at_seq, read_seq) \
         VALUES ($1, $2, 2, 1, $3, 0) ON CONFLICT (conversation_id, user_id) DO UPDATE SET \
         role = excluded.role, visible_from_seq = excluded.visible_from_seq, \
         left_at_seq = excluded.left_at_seq, read_seq = excluded.read_seq",
    )
    .bind(GROUP.0)
    .bind(AGENT.0)
    .bind(left_at_seq)
    .execute(pool)
    .await
    .expect("the statement of the version before");
}

/// The version before stores a file of 7 bytes that `user` uploaded.
async fn old_upload(pool: &PgPool, user: UserId) {
    sqlx::query(
        "INSERT INTO messaging.attachment_uploads (user_id, at, bytes, kind) \
         VALUES ($1, now(), 7, 2)",
    )
    .bind(user.0)
    .execute(pool)
    .await
    .expect("the statement of the version before");
}

/// The version before renews the push subscription of the agent's device.
async fn old_subscription(pool: &PgPool, messages: bool) {
    sqlx::query(
        "INSERT INTO messaging.push_subscription AS s \
             (device_id, endpoint, p256dh, auth, who_key, calls, missed_calls, messages, \
              renewed_at) \
         VALUES ($1, 'https://push.example/a', $2, $3, $4, true, true, $5, now()) \
         ON CONFLICT (device_id) DO UPDATE SET messages = excluded.messages",
    )
    .bind(DEVICE.0)
    .bind(vec![4_u8; 65])
    .bind(vec![7_u8; 16])
    .bind(vec![1_u8; 32])
    .bind(messages)
    .execute(pool)
    .await
    .expect("the statement of the version before");
}

/// A subscription from before goes by its messages, and the version before can still renew it.
async fn assert_sessions_go_by_messages(store: &PgStore, messages: bool) {
    let read = store.push_subscription(DEVICE, AGENT, Utc::now()).await;
    let kinds = read.unwrap().expect("the subscription").kinds;
    assert_eq!(kinds.sessions, SessionKinds::default());
    assert_eq!(kinds.include(PushKind::SessionQuestion), messages);
}

async fn left_title(store: &PgStore) -> Option<String> {
    let mut tx = store.begin().await.unwrap();
    let member = tx.get_member(GROUP, AGENT).await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    member.left_title
}

#[tokio::test]
async fn what_the_version_before_writes_counts_as_not_known() {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("the Postgres port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let known = MIGRATOR.iter().filter(|migration| migration.version < 46);
    let before = Migrator {
        migrations: Cow::Owned(known.cloned().collect()),
        ..Migrator::DEFAULT
    };
    run_migrations(&url, &before)
        .await
        .expect("migrate to 0045");
    let options = PgPoolOptions::new().max_connections(2);
    let pool = options.connect(&url).await.expect("connect");
    for user in [AGENT, PEER, OTHER] {
        sqlx::query("INSERT INTO messaging.known_user (user_id) VALUES ($1)")
            .bind(user.0)
            .execute(&pool)
            .await
            .expect("a user");
    }
    sqlx::query(
        "INSERT INTO messaging.conversation (conversation_id, kind, title, created_by) \
         VALUES ($1, 2, 'Now', $2)",
    )
    .bind(GROUP.0)
    .bind(PEER.0)
    .execute(&pool)
    .await
    .expect("a group");
    old_block(&pool, PEER).await;
    old_member(&pool, Some(3)).await;
    old_upload(&pool, PEER).await;
    sqlx::query("INSERT INTO messaging.member_device (device_id, user_id) VALUES ($1, $2)")
        .bind(DEVICE.0)
        .bind(AGENT.0)
        .execute(&pool)
        .await
        .expect("a device");
    old_subscription(&pool, true).await;

    run_migrations(&url, &MIGRATOR)
        .await
        .expect("migrate the rest");
    let store = PgStore::new(pool.clone());
    assert_sessions_go_by_messages(&store, true).await;
    old_subscription(&pool, false).await;
    assert_sessions_go_by_messages(&store, false).await;
    old_block(&pool, OTHER).await;
    let mut tx = store.begin().await.unwrap();
    for peer in [PEER, OTHER] {
        assert_eq!(tx.is_owners_block(AGENT, peer).await, Ok(None));
    }
    tx.rollback().await.unwrap();
    assert_eq!(left_title(&store).await, None, "a leave from before");

    let mut tx = store.begin().await.unwrap();
    tx.insert_member(Member {
        conversation_id: GROUP,
        user_id: AGENT,
        role: Role::Member,
        visible_from_seq: 1,
        left_at_seq: Some(5),
        read_seq: 0,
        left_title: Some("Then".to_owned()),
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(left_title(&store).await.as_deref(), Some("Then"));
    // The version before lets the agent in again and records the next leave.
    old_member(&pool, None).await;
    assert_eq!(left_title(&store).await, None);
    old_member(&pool, Some(9)).await;
    assert_eq!(left_title(&store).await, None, "the title of another leave");
    old_upload(&pool, PEER).await;
    let usage = store.quota_usage(PEER, Utc::now()).await.unwrap();
    assert_eq!(
        (usage.uploads_last_hour, usage.file_bytes_last_day),
        (2, 14)
    );
    pool.close().await;
}
