//! The stops of agents' chats, in `messaging.agent_stop`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{DomainResult, StopTx, UserId};
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl StopTx for PgTx {
    async fn put_stop(
        &mut self,
        agent: UserId,
        peer: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let written = sqlx::query(
            "INSERT INTO messaging.agent_stop (agent_id, peer_id, stopped_at) \
             VALUES ($1, $2, $3) ON CONFLICT (agent_id, peer_id) DO NOTHING",
        )
        .bind(agent.0)
        .bind(peer.0)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(written.rows_affected() > 0)
    }

    async fn delete_stop(&mut self, agent: UserId, peer: UserId) -> DomainResult<bool> {
        let deleted =
            sqlx::query("DELETE FROM messaging.agent_stop WHERE agent_id = $1 AND peer_id = $2")
                .bind(agent.0)
                .bind(peer.0)
                .execute(self.conn())
                .await
                .map_err(store_error)?;
        Ok(deleted.rows_affected() > 0)
    }

    async fn is_stopped(&mut self, a: UserId, b: UserId) -> DomainResult<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM messaging.agent_stop \
             WHERE (agent_id = $1 AND peer_id = $2) OR (agent_id = $2 AND peer_id = $1))",
        )
        .bind(a.0)
        .bind(b.0)
        .fetch_one(self.conn())
        .await
        .map_err(store_error)
    }

    async fn stops_of(&mut self, agent: UserId) -> DomainResult<Vec<UserId>> {
        let peers: Vec<Uuid> = sqlx::query_scalar(
            "SELECT peer_id FROM messaging.agent_stop WHERE agent_id = $1 ORDER BY peer_id",
        )
        .bind(agent.0)
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        Ok(peers.into_iter().map(UserId).collect())
    }

    async fn forget_stops(&mut self, user: UserId) -> DomainResult<()> {
        // Two agents stopped with each other may be deleted at the same time. Both deletions
        // lock their shared rows in one order, so neither waits for the other in a circle.
        sqlx::query(
            "WITH named AS MATERIALIZED ( \
               SELECT agent_id, peer_id FROM messaging.agent_stop \
               WHERE agent_id = $1 OR peer_id = $1 \
               ORDER BY agent_id, peer_id FOR UPDATE) \
             DELETE FROM messaging.agent_stop AS stop USING named \
             WHERE stop.agent_id = named.agent_id AND stop.peer_id = named.peer_id",
        )
        .bind(user.0)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }
}
