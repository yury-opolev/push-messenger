//! `push-audit migrate`: the migrations and the grants of the hot database.

use crate::hot_world::HotWorld;

#[tokio::test]
async fn the_migrate_subcommand_migrates_the_hot_database_and_grants_its_roles() {
    let world = HotWorld::bare().await;
    let url = world.owner_url.clone();

    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_push-audit"))
            .arg("migrate")
            .env("PUSH_DATABASE_URL", url)
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    assert!(output.status.success(), "{output:?}");
    let privileges: (bool, bool, bool) = sqlx::query_as(
        "SELECT has_table_privilege('push_audit_writer', 'audit.record', 'INSERT'), \
                has_table_privilege('push_audit_writer', 'audit.record', 'SELECT'), \
                has_table_privilege('push_audit_export', 'audit.record', 'SELECT')",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(privileges, (true, false, true));
}

#[tokio::test]
async fn the_migrate_subcommand_refuses_a_role_name_that_is_not_one() {
    let output = tokio::task::spawn_blocking(|| {
        std::process::Command::new(env!("CARGO_BIN_EXE_push-audit"))
            .arg("migrate")
            .env(
                "PUSH_DATABASE_URL",
                "postgres://owner@127.0.0.1:1/push_audit",
            )
            .env("PUSH_AUDIT_HOT_WRITER_ROLE", "writer\"; --")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("PUSH_AUDIT_HOT_WRITER_ROLE"), "{error}");
}
