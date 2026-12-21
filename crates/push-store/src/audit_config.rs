//! The effective audit settings that the services ran with (A2, migration 0023).
//!
//! message-svc registers its settings when it starts with audit on, and push-audit at the
//! start of each drain session. Whoever changes the current version queues an
//! `audit.config` record in the same transaction, so each change is in the trail once,
//! whether or not push-audit ran meanwhile.

use sqlx::PgConnection;

/// Makes `version` the current settings, and remembers it with its redacted `settings`.
/// `None` when it was current already; otherwise the version before, if there was one.
pub async fn register_audit_config(
    connection: &mut PgConnection,
    version: &str,
    settings: &str,
) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query(
        "INSERT INTO messaging.audit_config_version (version, settings) VALUES ($1, $2) \
         ON CONFLICT (version) DO NOTHING",
    )
    .bind(version)
    .bind(settings)
    .execute(&mut *connection)
    .await?;
    let first = sqlx::query(
        "INSERT INTO messaging.audit_config_current (version) VALUES ($1) \
         ON CONFLICT (singleton) DO NOTHING",
    )
    .bind(version)
    .execute(&mut *connection)
    .await?;
    if first.rows_affected() == 1 {
        return Ok(Some(None));
    }
    let current: String =
        sqlx::query_scalar("SELECT version FROM messaging.audit_config_current FOR UPDATE")
            .fetch_one(&mut *connection)
            .await?;
    if current == version {
        return Ok(None);
    }
    sqlx::query("UPDATE messaging.audit_config_current SET version = $1, changed_at = now()")
        .bind(version)
        .execute(connection)
        .await?;
    Ok(Some(Some(current)))
}
