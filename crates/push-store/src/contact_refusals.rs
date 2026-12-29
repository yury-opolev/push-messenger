//! Refused contact requests and pauses in PostgreSQL (migration 0040).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{ContactRefusalTx, ContactState, DomainResult, UserId};

use crate::codes::encode;
use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl ContactRefusalTx for PgTx {
    async fn log_contact_refusal(
        &mut self,
        sender: UserId,
        at: DateTime<Utc>,
        since: DateTime<Utc>,
    ) -> DomainResult<u32> {
        sqlx::query(
            "DELETE FROM messaging.contact_refusal WHERE sender_id = $1 AND refused_at <= $2",
        )
        .bind(sender.0)
        .bind(since)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        sqlx::query(
            "INSERT INTO messaging.contact_refusal (sender_id, refused_at) VALUES ($1, $2)",
        )
        .bind(sender.0)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM messaging.contact_refusal WHERE sender_id = $1",
        )
        .bind(sender.0)
        .fetch_one(self.conn())
        .await
        .map_err(store_error)?;
        Ok(u32::try_from(left).unwrap_or(u32::MAX))
    }

    async fn contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        sqlx::query_scalar(
            "SELECT paused_until FROM messaging.contact_request_pause WHERE sender_id = $1",
        )
        .bind(sender.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)
    }

    async fn start_contact_pause(
        &mut self,
        sender: UserId,
        until: DateTime<Utc>,
    ) -> DomainResult<()> {
        sqlx::query(
            "WITH forgotten AS (DELETE FROM messaging.contact_refusal WHERE sender_id = $1) \
             INSERT INTO messaging.contact_request_pause (sender_id, paused_until) \
             VALUES ($1, $2) \
             ON CONFLICT (sender_id) DO UPDATE SET paused_until = excluded.paused_until",
        )
        .bind(sender.0)
        .bind(until)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn end_contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        sqlx::query_scalar(
            "DELETE FROM messaging.contact_request_pause WHERE sender_id = $1 \
             RETURNING paused_until",
        )
        .bind(sender.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)
    }

    async fn prune_contact_refusals(
        &mut self,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        // Rows that another transaction holds are left for the next sweep, so two sweeps or a
        // sweep and a refusal never wait for each other.
        sqlx::query(
            "WITH ended AS ( \
               DELETE FROM messaging.contact_request_pause WHERE sender_id IN ( \
                 SELECT sender_id FROM messaging.contact_request_pause \
                 WHERE paused_until <= $2 FOR UPDATE SKIP LOCKED)) \
             DELETE FROM messaging.contact_refusal WHERE refusal_id IN ( \
               SELECT refusal_id FROM messaging.contact_refusal \
               WHERE refused_at <= $1 FOR UPDATE SKIP LOCKED)",
        )
        .bind(since)
        .bind(now)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn drop_unanswerable_requests(&mut self, limit: u32) -> DomainResult<u32> {
        // State 1 is `RequestedOut`, written out so that the plan can use the partial index.
        // Both rows of a request are written in one transaction, so one statement never sees
        // only half of a new request.
        let removed = sqlx::query(
            "DELETE FROM messaging.contact WHERE (owner_id, peer_id) IN ( \
               SELECT mine.owner_id, mine.peer_id FROM messaging.contact mine \
               WHERE mine.state = 1 AND NOT EXISTS ( \
                 SELECT 1 FROM messaging.contact theirs \
                 WHERE theirs.owner_id = mine.peer_id AND theirs.peer_id = mine.owner_id \
                   AND theirs.state = $1) \
               LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(encode(ContactState::RequestedIn))
        .bind(i64::from(limit))
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(u32::try_from(removed.rows_affected()).unwrap_or(u32::MAX))
    }
}
