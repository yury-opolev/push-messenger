//! The other sessions of the owner, for the agent of a session, and which of them are connected.

use std::sync::Arc;

use async_trait::async_trait;
use push_proto::session_place_key;
use redis::aio::ConnectionManager;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::Auth;
use crate::error::AuthError;
use crate::limits::REDIS_TIMEOUT;

/// Which session agents are connected. The gateway writes that down.
#[async_trait]
pub(crate) trait Places: std::fmt::Debug + Send + Sync {
    /// For each of `agents`, whether it is connected; `None` when that is not known now.
    async fn taken(&self, agents: &[Uuid]) -> Option<Vec<bool>>;
}

/// The places as the gateway keeps them in Redis.
pub(crate) struct RedisPlaces {
    redis: ConnectionManager,
}

impl std::fmt::Debug for RedisPlaces {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RedisPlaces")
    }
}

impl RedisPlaces {
    pub(crate) fn new(redis: ConnectionManager) -> Self {
        Self { redis }
    }
}

#[async_trait]
impl Places for RedisPlaces {
    async fn taken(&self, agents: &[Uuid]) -> Option<Vec<bool>> {
        if agents.is_empty() {
            return Some(Vec::new());
        }
        let mut pipeline = redis::pipe();
        for agent in agents {
            pipeline.exists(session_place_key(*agent));
        }
        let mut redis = self.redis.clone();
        let asked = tokio::time::timeout(REDIS_TIMEOUT, pipeline.query_async(&mut redis)).await;
        asked.ok()?.ok()
    }
}

impl Auth {
    pub(crate) fn with_places(mut self, places: Arc<dyn Places>) -> Self {
        self.places = Some(places);
        self
    }

    /// The other sessions of the owner of the session agent `agent` that are not archived,
    /// oldest first. Not found for anybody else.
    pub(crate) async fn other_sessions(&self, agent: Uuid) -> Result<Vec<Value>, AuthError> {
        self.computer_settings()?;
        let rows = sqlx::query(
            "SELECT s.user_id, a.display_name, c.computer_id, c.name, a.handle::text FROM auth.session_agent s \
             JOIN auth.user_account a USING (user_id) JOIN auth.computer c USING (computer_id) \
             WHERE a.owner_user_id = (SELECT me.owner_user_id FROM auth.user_account me \
             JOIN auth.session_agent USING (user_id) WHERE me.user_id = $1) \
             AND a.disabled_at IS NULL AND (s.archived_at IS NULL OR s.user_id = $1) \
             ORDER BY s.user_id",
        )
        .bind(agent)
        .fetch_all(&self.pool)
        .await?;
        // The caller is in the answer, unless it is no session agent.
        if rows.is_empty() {
            return Err(AuthError::NotFound);
        }
        let others: Vec<_> = rows
            .iter()
            .filter(|row| row.get::<Uuid, _>(0) != agent)
            .collect();
        let ids: Vec<Uuid> = others.iter().map(|row| row.get(0)).collect();
        let connected = match &self.places {
            Some(places) => places.taken(&ids).await,
            None => None,
        };
        let sessions = others.iter().enumerate().map(|(index, row)| {
            json!({
                "user_id": row.get::<Uuid, _>(0),
                "handle": row.get::<String, _>(4),
                "display_name": row.get::<String, _>(1),
                "computer_id": row.get::<Uuid, _>(2),
                "computer_name": row.get::<String, _>(3),
                "online": connected.as_ref().and_then(|all| all.get(index)),
            })
        });
        Ok(sessions.collect())
    }
}
