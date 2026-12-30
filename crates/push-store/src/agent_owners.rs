//! The owners of agents, and the computers of session agents, in PostgreSQL (migrations 0004
//! and 0041).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{AgentOwnerTx, ComputerId, DomainError, DomainResult, UserId};
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl AgentOwnerTx for PgTx {
    async fn record_agent_owner(&mut self, agent: UserId, owner: UserId) -> DomainResult<bool> {
        let inserted = sqlx::query(
            "INSERT INTO messaging.agent_owner (agent_user_id, owner_user_id) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING RETURNING 1",
        )
        .bind(agent.0)
        .bind(owner.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        let existing: Uuid = sqlx::query_scalar(
            "SELECT owner_user_id FROM messaging.agent_owner WHERE agent_user_id = $1",
        )
        .bind(agent.0)
        .fetch_one(self.conn())
        .await
        .map_err(store_error)?;
        if existing != owner.0 {
            return Err(DomainError::Store("agent owner mismatch".into()));
        }
        Ok(inserted.is_some())
    }

    async fn record_session_agent(
        &mut self,
        agent: UserId,
        computer: ComputerId,
    ) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.session_agent (agent_user_id, computer_id) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(agent.0)
        .bind(computer.0)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn note_archive_change(
        &mut self,
        agent: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let noted = sqlx::query(
            "UPDATE messaging.session_agent SET archive_changed_at = $2 \
             WHERE agent_user_id = $1 \
             AND (archive_changed_at IS NULL OR archive_changed_at < $2)",
        )
        .bind(agent.0)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(noted.rows_affected() > 0)
    }

    async fn session_computer(&mut self, user: UserId) -> DomainResult<Option<ComputerId>> {
        let computer: Option<Uuid> = sqlx::query_scalar(
            "SELECT computer_id FROM messaging.session_agent WHERE agent_user_id = $1",
        )
        .bind(user.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        Ok(computer.map(ComputerId))
    }
}
