//! The roles that the chart's init script creates for the bundled PostgreSQL: the script's own
//! SQL, run on a new server, then the migrations and grants of the hot database.

use sqlx::PgPool;

use crate::hot_world::HotWorld;

async fn allowed(pool: &PgPool, role: &str, privilege: &str) -> bool {
    sqlx::query_scalar("SELECT has_table_privilege($1, 'audit.record', $2)")
        .bind(role)
        .bind(privilege)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_init_sql_creates_no_superuser_and_a_login_that_does_not_inherit() {
    let world = HotWorld::bare().await;

    let roles = |condition: &'static str| {
        let pool = world.owner.clone();
        async move {
            let query = format!(
                "SELECT rolname::text FROM pg_roles \
                 WHERE rolname LIKE 'push\\_audit%' AND ({condition}) ORDER BY rolname"
            );
            sqlx::query_scalar::<_, String>(&query)
                .fetch_all(&pool)
                .await
                .unwrap()
        }
    };

    assert_eq!(
        roles("true").await,
        [
            "push_audit",
            "push_audit_export",
            "push_audit_keys",
            "push_audit_maintenance",
            "push_audit_owner",
            "push_audit_writer",
        ]
    );
    let privileged = "rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls";
    assert!(roles(privileged).await.is_empty());
    assert_eq!(roles("NOT rolinherit").await, ["push_audit"]);
    assert_eq!(
        roles("rolcanlogin").await,
        ["push_audit", "push_audit_owner"]
    );
}

#[tokio::test]
async fn the_login_reaches_its_database_and_public_does_not() {
    let world = HotWorld::bare().await;

    let reach = |role: &'static str, database: &'static str| {
        let pool = world.owner.clone();
        async move {
            sqlx::query_scalar::<_, bool>("SELECT has_database_privilege($1, $2, 'CONNECT')")
                .bind(role)
                .bind(database)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    assert!(reach("push_audit", "push_audit").await);
    assert!(reach("push_audit", "push_messaging").await);
    assert!(!reach("chat", "push_audit").await);
    let owner: String = sqlx::query_scalar(
        "SELECT pg_get_userbyid(datdba)::text FROM pg_database WHERE datname = 'push_audit'",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(owner, "push_audit_owner");
}

#[tokio::test]
async fn the_writer_may_only_insert_and_export_may_only_select() {
    let world = HotWorld::new().await;

    for privilege in ["SELECT", "UPDATE", "DELETE"] {
        assert!(
            !allowed(&world.owner, "push_audit_writer", privilege).await,
            "{privilege}"
        );
    }
    assert!(allowed(&world.owner, "push_audit_writer", "INSERT").await);
    assert!(allowed(&world.owner, "push_audit_export", "SELECT").await);
    for privilege in ["INSERT", "UPDATE", "DELETE"] {
        assert!(
            !allowed(&world.owner, "push_audit_export", privilege).await,
            "{privilege}"
        );
    }
}
