//! The blocks of the in-memory store.

use async_trait::async_trait;

use super::InMemoryTx;
use crate::contacts::{Block, BlockTx};
use crate::error::DomainResult;
use crate::ids::UserId;
use crate::model::ContactState;
use crate::store::Tx;

#[async_trait]
impl BlockTx for InMemoryTx {
    async fn put_block(&mut self, user: UserId, peer: UserId, block: Block) -> DomainResult<()> {
        self.put_contact(user, peer, ContactState::Blocked).await?;
        self.work.blocks.insert((user, peer), block);
        Ok(())
    }

    async fn claim_block(&mut self, user: UserId, peer: UserId) -> DomainResult<bool> {
        let pair = (user, peer);
        if self.work.contacts.get(&pair) != Some(&ContactState::Blocked) {
            return Ok(false);
        }
        let unnoted = Block {
            sees_peer: false,
            by_owner: false,
        };
        let block = self.work.blocks.entry(pair).or_insert(unnoted);
        Ok(!std::mem::replace(&mut block.by_owner, true))
    }

    async fn is_owners_block(&mut self, user: UserId, peer: UserId) -> DomainResult<Option<bool>> {
        let block = self.work.blocks.get(&(user, peer));
        Ok(block.map(|block| block.by_owner))
    }
}
