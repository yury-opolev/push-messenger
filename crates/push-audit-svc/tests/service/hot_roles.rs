//! The roles of the hot database: what each may do, and what it may not.

use sqlx::PgPool;
use uuid::Uuid;

use crate::hot_world::{HotWorld, state};

const INSERT: &str = "INSERT INTO audit.record \
    (day, shard, seq, record_id, actor_id, kind, occurred_at, line) \
    VALUES ('2026-12-20', 0, 1, $1, $1, 'message.sent', now(), '{}') ON CONFLICT DO NOTHING";

async fn with_partition() -> HotWorld {
    let world = HotWorld::new().await;
    let maintenance = world.acting_as("push_audit_maintenance").await;
    sqlx::query("SELECT audit.create_day('2026-12-20')")
        .execute(&maintenance)
        .await
        .unwrap();
    world
}

async fn insert(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(INSERT).bind(id).execute(pool).await.map(drop)
}

#[tokio::test]
async fn writer_inserts_but_cannot_select_update_or_delete() {
    let world = with_partition().await;
    let writer = world.acting_as("push_audit_writer").await;

    insert(&writer, Uuid::now_v7()).await.unwrap();

    for statement in [
        "SELECT * FROM audit.record",
        "UPDATE audit.record SET kind = 'x'",
        "DELETE FROM audit.record",
        "SELECT * FROM audit.loaded_day",
    ] {
        let refused = sqlx::query(statement).execute(&writer).await.unwrap_err();
        assert_eq!(state(refused), "42501", "{statement}");
    }
}

#[tokio::test]
async fn insert_on_conflict_do_nothing_works_for_insert_only_writer() {
    let world = with_partition().await;
    let writer = world.acting_as("push_audit_writer").await;
    let id = Uuid::now_v7();

    insert(&writer, id).await.unwrap();
    insert(&writer, id).await.unwrap();

    assert_eq!(world.rows().await, 1);
}

#[tokio::test]
async fn export_reads_but_cannot_insert() {
    let world = with_partition().await;
    let export = world.acting_as("push_audit_export").await;

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.record")
        .fetch_one(&export)
        .await
        .unwrap();
    let refused = insert(&export, Uuid::now_v7()).await.unwrap_err();

    assert_eq!(rows, 0);
    assert_eq!(state(refused), "42501");
}

#[tokio::test]
async fn maintenance_cannot_touch_tables_only_functions() {
    let world = with_partition().await;
    let maintenance = world.acting_as("push_audit_maintenance").await;

    let refused = sqlx::query("SELECT count(*) FROM audit.record")
        .execute(&maintenance)
        .await
        .unwrap_err();
    let days: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.day_status()")
        .fetch_one(&maintenance)
        .await
        .unwrap();

    assert_eq!(state(refused), "42501");
    assert_eq!(days, 1);
}

#[tokio::test]
async fn the_login_itself_holds_no_rights_it_does_not_act_with() {
    let world = with_partition().await;
    let login = world.connector().single().await.unwrap();

    let refused = sqlx::query("SELECT count(*) FROM audit.record")
        .execute(&login)
        .await
        .unwrap_err();

    assert_eq!(state(refused), "42501");
}

#[tokio::test]
async fn chat_role_has_no_access() {
    let world = HotWorld::new().await;

    let refused = PgPool::connect(&world.chat_url).await.unwrap_err();

    assert_eq!(state(refused), "42501");
}

#[tokio::test]
async fn drop_day_refuses_a_day_without_marker() {
    let world = with_partition().await;
    let maintenance = world.acting_as("push_audit_maintenance").await;

    let refused = sqlx::query("SELECT audit.drop_day('2026-12-20')")
        .execute(&maintenance)
        .await
        .unwrap_err();

    assert_eq!(state(refused), "23514");
}

#[tokio::test]
async fn the_keys_role_reaches_the_keys_and_no_record() {
    let world = with_partition().await;
    let keys = world.acting_as("push_audit_keys").await;
    let subject = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO audit.data_key (subject, month, generation, wrapped) \
         VALUES ($1, '2026-12-01', 1, '{}')",
    )
    .bind(subject)
    .execute(&keys)
    .await
    .unwrap();
    let removed = sqlx::query("DELETE FROM audit.data_key WHERE subject = $1")
        .bind(subject)
        .execute(&keys)
        .await
        .unwrap();

    assert_eq!(removed.rows_affected(), 1);
    for statement in [
        "SELECT * FROM audit.record",
        "UPDATE audit.key_destruction SET reason = 'x'",
        "DELETE FROM audit.key_destruction",
    ] {
        let refused = sqlx::query(statement).execute(&keys).await.unwrap_err();
        assert_eq!(state(refused), "42501", "{statement}");
    }
}

#[tokio::test]
async fn no_other_role_reads_the_keys_and_maintenance_expires_a_subject_through_a_function() {
    let world = with_partition().await;
    let writer = world.acting_as("push_audit_writer").await;
    let maintenance = world.acting_as("push_audit_maintenance").await;
    let export = world.acting_as("push_audit_export").await;
    let id = Uuid::now_v7();
    insert(&writer, id).await.unwrap();

    for pool in [&writer, &export, &maintenance] {
        let refused = sqlx::query("SELECT * FROM audit.data_key")
            .execute(pool)
            .await
            .unwrap_err();
        assert_eq!(state(refused), "42501");
    }
    let removed: i64 = sqlx::query_scalar("SELECT audit.expire_subject($1, '2026-12-21')")
        .bind(id)
        .fetch_one(&maintenance)
        .await
        .unwrap();

    assert_eq!(removed, 1);
    assert_eq!(world.rows().await, 0);
}

#[tokio::test]
async fn create_day_is_idempotent_and_granting_again_changes_nothing() {
    let world = with_partition().await;
    let maintenance = world.acting_as("push_audit_maintenance").await;

    for _ in 0..2 {
        sqlx::query("SELECT audit.create_day('2026-12-20')")
            .execute(&maintenance)
            .await
            .unwrap();
    }
    world.migrate().await;

    let days: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.day_status()")
        .fetch_one(&maintenance)
        .await
        .unwrap();
    assert_eq!(days, 1);
}
