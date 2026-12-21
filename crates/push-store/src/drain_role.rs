//! The narrow access of the audit trail's sink writer (docs/audit-trail.md).

use sqlx::PgPool;

use crate::connect::is_principal_name;

/// Grants `role` what the sink writer needs in `push_messaging`: it reads and deletes the
/// rows of `messaging.audit_outbox`, and nothing else. Run it as the owner after every
/// migration. Idempotent.
pub async fn grant_audit_drain_access(pool: &PgPool, role: &str) -> Result<(), sqlx::Error> {
    if !is_principal_name(role) {
        return Err(sqlx::Error::Configuration(
            "the audit drain role name is not valid".into(),
        ));
    }
    let grants = format!(
        "GRANT USAGE ON SCHEMA messaging TO \"{role}\"; \
         GRANT SELECT, DELETE ON messaging.audit_outbox TO \"{role}\""
    );
    sqlx::raw_sql(&grants).execute(pool).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_role_name_that_could_change_the_statement_is_refused_before_connecting() {
        let pool = PgPool::connect_lazy("postgres://owner@127.0.0.1:1/push_messaging").unwrap();

        let refused = grant_audit_drain_access(&pool, "drain\"; DROP TABLE x; --").await;

        assert!(matches!(refused, Err(sqlx::Error::Configuration(_))));
    }
}
