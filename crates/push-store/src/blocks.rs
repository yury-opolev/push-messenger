//! Blocks in `messaging.contact`, and who set them (migration 0046).

use async_trait::async_trait;
use push_domain::{Block, BlockTx, ContactState, DomainResult, UserId};

use crate::codes::encode;
use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl BlockTx for PgTx {
    async fn put_block(&mut self, user: UserId, peer: UserId, block: Block) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.contact \
             (owner_id, peer_id, state, sees_peer, blocked_by_owner) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (owner_id, peer_id) \
             DO UPDATE SET state = excluded.state, sees_peer = excluded.sees_peer, \
                           blocked_by_owner = excluded.blocked_by_owner, updated_at = now()",
        )
        .bind(user.0)
        .bind(peer.0)
        .bind(encode(ContactState::Blocked))
        .bind(block.sees_peer)
        .bind(block.by_owner)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn claim_block(&mut self, user: UserId, peer: UserId) -> DomainResult<bool> {
        let claimed = sqlx::query(
            "UPDATE messaging.contact SET blocked_by_owner = true, updated_at = now() \
             WHERE owner_id = $1 AND peer_id = $2 AND state = $3 \
               AND blocked_by_owner IS DISTINCT FROM true",
        )
        .bind(user.0)
        .bind(peer.0)
        .bind(encode(ContactState::Blocked))
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(claimed.rows_affected() > 0)
    }

    async fn is_owners_block(&mut self, user: UserId, peer: UserId) -> DomainResult<Option<bool>> {
        let by_owner: Option<Option<bool>> = sqlx::query_scalar(
            "SELECT blocked_by_owner FROM messaging.contact \
             WHERE owner_id = $1 AND peer_id = $2 AND state = $3",
        )
        .bind(user.0)
        .bind(peer.0)
        .bind(encode(ContactState::Blocked))
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        Ok(by_owner.flatten())
    }
}
