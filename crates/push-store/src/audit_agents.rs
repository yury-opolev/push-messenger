//! The agent action tables of the `messaging` schema (migration 0026): the batches that were
//! queued and the software each agent's bridge reported.

use chrono::{DateTime, Utc};
use push_domain::audit::AgentVersions;
use sqlx::PgConnection;
use uuid::Uuid;

/// Claims `batch` for `agent`. `false` when it was claimed before. Forgets up to 100 claims
/// more than a day older than `at`.
pub async fn claim_agent_batch(
    connection: &mut PgConnection,
    batch: Uuid,
    agent: Uuid,
    at: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "DELETE FROM messaging.audit_agent_batch WHERE (agent_id, batch_id) IN ( \
             SELECT agent_id, batch_id FROM messaging.audit_agent_batch \
             WHERE at < $1 - interval '1 day' ORDER BY at LIMIT 100 FOR UPDATE SKIP LOCKED)",
    )
    .bind(at)
    .execute(&mut *connection)
    .await?;
    let claimed = sqlx::query(
        "INSERT INTO messaging.audit_agent_batch (agent_id, batch_id, at) VALUES ($1, $2, $3) \
         ON CONFLICT (agent_id, batch_id) DO NOTHING",
    )
    .bind(agent)
    .bind(batch)
    .bind(at)
    .execute(connection)
    .await?;
    Ok(claimed.rows_affected() == 1)
}

/// Stores what the agent's bridge reported. The agent must have an owner row.
pub async fn report_agent_client(
    connection: &mut PgConnection,
    agent: Uuid,
    versions: &AgentVersions,
    at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO messaging.audit_agent_client \
             (agent_id, bridge_version, tray_version, backend_name, backend_version, reported_at) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (agent_id) DO UPDATE SET bridge_version = EXCLUDED.bridge_version, \
             tray_version = EXCLUDED.tray_version, backend_name = EXCLUDED.backend_name, \
             backend_version = EXCLUDED.backend_version, reported_at = EXCLUDED.reported_at",
    )
    .bind(agent)
    .bind(&versions.bridge)
    .bind(&versions.tray)
    .bind(&versions.backend_name)
    .bind(&versions.backend_version)
    .bind(at)
    .execute(connection)
    .await
    .map(drop)
}
