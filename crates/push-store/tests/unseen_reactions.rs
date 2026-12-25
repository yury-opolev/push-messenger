//! Migration 0038 on reactions from before it, on real PostgreSQL (Docker must be running).

use std::borrow::Cow;

use push_domain::{ConversationId, UserId};
use push_store::{MIGRATOR, PgStore, run_migrations};
use push_testkit::{Backend, World};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use uuid::Uuid;

/// Alice (1) wrote two messages to Bob (2), and Bob reacted to the first.
const BEFORE: &str = "
    INSERT INTO messaging.known_user (user_id) VALUES
        ('00000000-0000-0000-0000-000000000001'), ('00000000-0000-0000-0000-000000000002');
    INSERT INTO messaging.conversation (conversation_id, kind, created_by, last_seq) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 1, '00000000-0000-0000-0000-000000000001', 2);
    INSERT INTO messaging.conversation_member
        (conversation_id, user_id, role, visible_from_seq)
        SELECT '00000000-0000-0000-0000-0000000000c1', user_id, 1, 1 FROM messaging.known_user;
    INSERT INTO messaging.message
        (conversation_id, seq, message_id, sender_id, client_msg_id, kind, content_type, body)
        SELECT '00000000-0000-0000-0000-0000000000c1', seq, gen_random_uuid(),
            '00000000-0000-0000-0000-000000000001', gen_random_uuid(), 1, 1, 'hi'
        FROM generate_series(1, 2) seq;
    INSERT INTO messaging.reaction_rev VALUES ('00000000-0000-0000-0000-0000000000c1', 1);
    INSERT INTO messaging.message_reaction VALUES
        ('00000000-0000-0000-0000-0000000000c1', 1,
         '00000000-0000-0000-0000-000000000002', 'x', 1);";

/// What the new version writes for Bob's reaction to the second message.
const AFTER: &str = "
    UPDATE messaging.reaction_rev SET last_rev = 2;
    INSERT INTO messaging.message_reaction VALUES
        ('00000000-0000-0000-0000-0000000000c1', 2,
         '00000000-0000-0000-0000-000000000002', 'x', 2,
         '00000000-0000-0000-0000-000000000001');";

#[derive(Clone)]
struct OneDatabase(PgPool);

impl Backend for OneDatabase {
    type Store = PgStore;

    async fn store(&self) -> PgStore {
        PgStore::new(self.0.clone())
    }

    async fn finish(&self) {}
}

#[tokio::test]
async fn only_reactions_from_after_the_migration_are_unseen() {
    let container = Postgres::default().with_tag("17-alpine").start();
    let container = container
        .await
        .expect("start Postgres (is Docker running?)");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let older = MIGRATOR.iter().filter(|migration| migration.version < 38);
    let before = Migrator {
        migrations: Cow::Owned(older.cloned().collect()),
        ..Migrator::DEFAULT
    };
    run_migrations(&url, &before).await.expect("migrate to 37");
    let pool = PgPool::connect(&url).await.expect("connect");
    sqlx::raw_sql(BEFORE).execute(&pool).await.unwrap();
    run_migrations(&url, &MIGRATOR)
        .await
        .expect("migrate the rest");

    let world = World::new(&OneDatabase(pool.clone())).await;
    let alice = UserId(Uuid::from_u128(1));
    let chat = ConversationId(Uuid::from_u128(0xc1));
    let unseen = || {
        world
            .svc
            .unseen_reactions(alice, std::slice::from_ref(&chat))
    };
    assert!(unseen().await.unwrap().is_empty());
    let authors: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT author_id FROM messaging.message_reaction")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(authors, [Some(alice.0)]);
    sqlx::raw_sql(AFTER).execute(&pool).await.unwrap();
    let unseen = unseen().await.unwrap().remove(&chat).unwrap();
    assert_eq!((unseen.latest.rev, unseen.count), (2, 1));
}
