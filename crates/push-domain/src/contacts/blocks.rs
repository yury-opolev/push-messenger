//! Blocks and who set them. An agent lifts only its own; what its owner blocked for it stays
//! until the owner lifts it.

use async_trait::async_trait;

use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::model::ContactState;
use crate::store::Tx;

/// What a new block records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// The one who blocks could see the other, a waiting request either way included.
    pub sees_peer: bool,
    /// The owner of the agent that blocks set it.
    pub by_owner: bool,
}

/// The blocks of a [`Tx`]: contact rows in the state `Blocked`.
#[async_trait]
pub trait BlockTx: Send {
    /// Inserts or replaces the row of `user` with a `Blocked` one. [`Tx::related_users`] counts
    /// it only when `sees_peer`. [`Tx::put_contact`] records no sight, and not who set it.
    async fn put_block(&mut self, user: UserId, peer: UserId, block: Block) -> DomainResult<()>;
    /// Makes the block of `user` one that the owner set, and keeps the rest of it. Returns
    /// whether that changed something; `false` without a block.
    async fn claim_block(&mut self, user: UserId, peer: UserId) -> DomainResult<bool>;
    /// Whether the owner set the block of `user`; `None` without a block, and for one that a
    /// version before 0.1.19 stored.
    async fn is_owners_block(&mut self, user: UserId, peer: UserId) -> DomainResult<Option<bool>>;
}

/// Whether `user` may block `peer` itself. An agent may not block its owner (`NotAllowed`), nor
/// somebody whose request waits for the owner (`OwnerDecides`).
pub(super) async fn check_block<T: Tx>(tx: &mut T, user: UserId, peer: UserId) -> DomainResult<()> {
    let Some(owner) = tx.agent_owner(user).await? else {
        return Ok(());
    };
    if owner == peer {
        return Err(DomainError::NotAllowed);
    }
    if tx.get_contact(user, peer).await? == Some(ContactState::RequestedIn) {
        return Err(DomainError::OwnerDecides);
    }
    Ok(())
}

/// `OwnerDecides` when `user` is an agent and its block of `peer` is not its own. One that nobody
/// noted counts as the owner's. The owner never blocks themselves for the agent, so such a block
/// is the agent's.
pub(super) async fn check_lift<T: Tx>(tx: &mut T, user: UserId, peer: UserId) -> DomainResult<()> {
    let Some(owner) = tx.agent_owner(user).await? else {
        return Ok(());
    };
    if owner == peer || tx.is_owners_block(user, peer).await? == Some(false) {
        return Ok(());
    }
    Err(DomainError::OwnerDecides)
}
