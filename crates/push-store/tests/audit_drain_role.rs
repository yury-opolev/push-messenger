//! The drain role may be missing on an existing volume: its existence is checked before it is granted.
//!
//! The test starts a Postgres container of its own (Docker must be running).

use push_store::{audit_role_exists, grant_audit_drain_access_if, migrate_database};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

#[tokio::test]
async fn a_missing_drain_role_is_reported_and_an_existing_one_is_granted() {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container.get_host_port_ipv4(5432).await.expect("the port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.expect("migrate");
    let pool: PgPool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect");

    assert!(!audit_role_exists(&pool, "push_audit").await.unwrap());
    let skipped = grant_audit_drain_access_if(&pool, "push_audit", true).await;
    assert!(!skipped.unwrap(), "an optional grant skips a missing role");
    let strict = grant_audit_drain_access_if(&pool, "push_audit", false).await;
    assert!(strict.is_err(), "a required grant of a missing role fails");

    sqlx::query("CREATE ROLE push_audit LOGIN NOSUPERUSER")
        .execute(&pool)
        .await
        .unwrap();
    assert!(audit_role_exists(&pool, "push_audit").await.unwrap());
    assert!(
        grant_audit_drain_access_if(&pool, "push_audit", true)
            .await
            .unwrap()
    );

    let refused = audit_role_exists(&pool, "x\"; DROP TABLE y; --").await;
    assert!(matches!(refused, Err(sqlx::Error::Configuration(_))));
}
