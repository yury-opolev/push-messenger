//! The rows of deleted reactions, on real PostgreSQL (Docker must be running). No read shows a
//! reaction to a deleted message, so only the table tells whether its rows are gone.

use push_domain::{MessageRef, ReactionChangeId, SetReaction};
use push_store::{PgStore, migrate_database};
use push_testkit::{Backend, World, delete};
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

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
async fn a_deleted_message_takes_the_rows_of_its_reactions_along() {
    let container = Postgres::default().with_tag("17-alpine").start();
    let container = container
        .await
        .expect("start Postgres (is Docker running?)");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.expect("migrate");
    let pool = PgPool::connect(&url).await.expect("connect");
    let world = World::new(&OneDatabase(pool.clone())).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let (kept, deleted) = (
        world.send(&alice, chat, "stays").await,
        world.send(&alice, chat, "goes").await,
    );
    for message in [&kept, &deleted] {
        let command = SetReaction {
            user: bob.user,
            change: ReactionChangeId::new(),
            conversation: chat,
            message: message.message_id,
            emoji: Some("\u{1f44d}".to_owned()),
        };
        world.svc.set_reaction(command).await.unwrap();
    }

    let command = delete(&alice, chat, MessageRef::Id(deleted.message_id));
    world.svc.delete_message(command).await.unwrap();

    let left: Vec<i64> = sqlx::query_scalar("SELECT seq FROM messaging.message_reaction")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, [kept.seq]);
}
