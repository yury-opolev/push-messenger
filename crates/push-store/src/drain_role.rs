//! The narrow access of the audit trail's sink writer, and the outbox limits of message-svc's
//! runtime role (docs/audit-trail.md).

use sqlx::PgPool;

use crate::connect::{is_principal_name, runtime_grants};

/// Grants `role` what the sink writer needs in `push_messaging`: it reads and deletes the
/// rows of `messaging.audit_outbox` and queues the trail's own records there, writes its
/// heartbeat, holds the drain lease, and records the chain start, acknowledged parts and
/// finalized days. It moves unreadable rows to `messaging.audit_quarantine` but cannot read
/// their payloads back: it may insert there and read only the time of each move. It reads which agents reported their software (`messaging.audit_agent_client`) and the agent ids of `messaging.agent_owner`. It reads the deletion tombstones and marks of accounts, and keeps the deleted accounts, the expired days, the legal hold state, the held versions and the outcome of the retention pass of the trail. It may lock the capacity rows, which needs `UPDATE` on a column: the
/// shard key, which the freed counts reference, so it cannot change. Nothing else. Run it as the owner after every migration. Idempotent.
pub async fn grant_audit_drain_access(pool: &PgPool, role: &str) -> Result<(), sqlx::Error> {
    check(role)?;
    let grants = format!(
        "GRANT USAGE ON SCHEMA messaging TO \"{role}\"; \
         GRANT SELECT, INSERT, DELETE ON messaging.audit_outbox TO \"{role}\"; \
         GRANT USAGE ON SEQUENCE messaging.audit_outbox_id_seq TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_sink_state TO \"{role}\"; \
         GRANT SELECT ON messaging.audit_capacity TO \"{role}\"; \
         GRANT UPDATE (shard) ON messaging.audit_capacity TO \"{role}\"; \
         GRANT SELECT, UPDATE ON messaging.audit_capacity_freed TO \"{role}\"; \
         GRANT SELECT, INSERT ON messaging.audit_unverified_run TO \"{role}\"; \
         GRANT SELECT, INSERT ON messaging.audit_config_version TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_config_current TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_drain_lease TO \"{role}\"; \
         GRANT SELECT, INSERT ON messaging.audit_finalized_day TO \"{role}\"; \
         GRANT SELECT, INSERT, DELETE ON messaging.audit_acked_part TO \"{role}\"; \
         GRANT SELECT, INSERT ON messaging.audit_chain_start TO \"{role}\"; \
         GRANT SELECT ON messaging.audit_agent_client TO \"{role}\"; \
         GRANT SELECT (agent_user_id) ON messaging.agent_owner TO \"{role}\"; \
         GRANT SELECT ON messaging.deleted_user, messaging.audit_deleted_account TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_deleted_subject TO \"{role}\"; \
         GRANT SELECT, INSERT ON messaging.audit_expired_day TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_hold_state TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE, DELETE ON messaging.audit_version_hold TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_retention_pass TO \"{role}\"; \
         GRANT SELECT, INSERT, UPDATE ON messaging.audit_day_family TO \"{role}\"; \
         GRANT SELECT, UPDATE, DELETE ON messaging.audit_attachment_copy TO \"{role}\"; \
         REVOKE ALL ON messaging.audit_quarantine FROM \"{role}\"; \
         GRANT INSERT, SELECT (quarantined_at) ON messaging.audit_quarantine TO \"{role}\""
    );
    sqlx::raw_sql(&grants).execute(pool).await.map(drop)
}

/// Grants message-svc's runtime `role` the use of the `messaging` schema, but leaves it only
/// `INSERT` on the audit outbox and `USAGE` on its id sequence. It queues records but cannot
/// read, change or delete them, or move the sequence. It may read the sink writer's state,
/// and change only the counts of pending and refused records. One transaction applies the grants and
/// the limits, so the role never holds the wider rights alone. Idempotent.
pub async fn grant_messaging_runtime_access(pool: &PgPool, role: &str) -> Result<(), sqlx::Error> {
    check(role)?;
    let statements = format!(
        "{}; \
         REVOKE SELECT, UPDATE, DELETE, TRUNCATE ON messaging.audit_outbox FROM \"{role}\"; \
         REVOKE SELECT, UPDATE ON SEQUENCE messaging.audit_outbox_id_seq FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_drain_lease FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_finalized_day FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_acked_part FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_chain_start FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_version_hold FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_retention_pass FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_quarantine FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_attachment_copy, messaging.audit_day_family FROM \"{role}\"; \
         GRANT INSERT, SELECT (object_id) ON messaging.audit_attachment_copy TO \"{role}\"; \
         REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON messaging.audit_sink_state FROM \"{role}\"; \
         REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON messaging.audit_capacity FROM \"{role}\"; \
         GRANT UPDATE (queued, refused, first_refused_at, refused_backlog, refused_watermark) \
             ON messaging.audit_capacity \
             TO \"{role}\"; \
         REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON messaging.audit_capacity_freed \
             FROM \"{role}\"; \
         REVOKE EXECUTE ON FUNCTION messaging.audit_remove_unreadable(bigint) FROM \"{role}\"; \
         REVOKE ALL ON messaging.audit_unverified_run FROM \"{role}\"; \
         REVOKE UPDATE, DELETE, TRUNCATE ON messaging.audit_config_version FROM \"{role}\"; \
         REVOKE DELETE, TRUNCATE ON messaging.audit_config_current FROM \"{role}\"",
        runtime_grants("messaging", role)?
    );
    let mut transaction = pool.begin().await?;
    sqlx::raw_sql(&statements)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await
}

/// Grants `role` the drain access, or with `optional` skips it while the role does not exist.
/// Returns whether it was granted. An existing volume of the bundled PostgreSQL has no audit
/// roles until the operator creates them, and its init scripts never rerun.
pub async fn grant_audit_drain_access_if(
    pool: &PgPool,
    role: &str,
    optional: bool,
) -> Result<bool, sqlx::Error> {
    if optional && !audit_role_exists(pool, role).await? {
        return Ok(false);
    }
    grant_audit_drain_access(pool, role).await.map(|()| true)
}

/// Whether the login `role` exists.
pub async fn audit_role_exists(pool: &PgPool, role: &str) -> Result<bool, sqlx::Error> {
    check(role)?;
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
        .bind(role)
        .fetch_one(pool)
        .await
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
        let restricted = grant_messaging_runtime_access(&pool, role).await;

        assert!(matches!(granted, Err(sqlx::Error::Configuration(_))));
        assert!(matches!(restricted, Err(sqlx::Error::Configuration(_))));
    }
}
