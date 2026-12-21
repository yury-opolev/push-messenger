//! The narrow access of the audit trail's sink writer, and the outbox limits of message-svc's
//! runtime role (docs/audit-trail.md).

use sqlx::PgPool;

use crate::connect::is_principal_name;

/// Grants `role` what the sink writer needs in `push_messaging`: it reads and deletes the
/// rows of `messaging.audit_outbox` and holds the drain lease. Nothing else. Run it as the
/// owner after every migration. Idempotent.
pub async fn grant_audit_drain_access(pool: &PgPool, role: &str) -> Result<(), sqlx::Error> {
    check(role)?;
    let grants = format!(
        "GRANT USAGE ON SCHEMA messaging TO \"{role}\"; \
         GRANT SELECT, DELETE ON messaging.audit_outbox TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_drain_lease TO \"{role}\""
    );
    sqlx::raw_sql(&grants).execute(pool).await.map(drop)
}

/// Leaves message-svc's runtime `role` only `INSERT` on the audit outbox, after the
/// schema-wide grant. It queues records but cannot read, change or delete them. Idempotent.
pub async fn restrict_audit_outbox(pool: &PgPool, role: &str) -> Result<(), sqlx::Error> {
    check(role)?;
    let revokes = format!(
        "REVOKE SELECT, UPDATE, DELETE, TRUNCATE ON messaging.audit_outbox FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_drain_lease FROM \"{role}\""
    );
    sqlx::raw_sql(&revokes).execute(pool).await.map(drop)
}

fn check(role: &str) -> Result<(), sqlx::Error> {
    if is_principal_name(role) {
        return Ok(());
    }
    Err(sqlx::Error::Configuration(
        "the audit role name is not valid".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_role_name_that_could_change_the_statement_is_refused_before_connecting() {
        let pool = PgPool::connect_lazy("postgres://owner@127.0.0.1:1/push_messaging").unwrap();
        let role = "drain\"; DROP TABLE x; --";

        let granted = grant_audit_drain_access(&pool, role).await;
        let restricted = restrict_audit_outbox(&pool, role).await;

        assert!(matches!(granted, Err(sqlx::Error::Configuration(_))));
        assert!(matches!(restricted, Err(sqlx::Error::Configuration(_))));
    }
}
