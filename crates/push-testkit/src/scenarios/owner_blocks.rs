//! Who may lift a block of an agent: its owner always, the agent only its own.

use chrono::TimeDelta;
use push_domain::{
    AgentPolicy, ContactState, DomainError, DomainResult, OwnerAction, Store, Tx, UserId,
};

use crate::world::{Person, World};
use crate::{Backend, Case, case_list};

/// An owner, their agent and somebody else.
struct Blocks<S> {
    world: World<S>,
    owner: Person,
    agent: Person,
    peer: Person,
}

impl<S: Store + Clone> Blocks<S> {
    async fn new<B: Backend<Store = S>>(backend: &B) -> Self {
        let world = World::new(backend).await;
        let owner = world.person().await;
        let agent = world.free_agent(&owner).await;
        let peer = world.person().await;
        world.notifier.take();
        Self {
            world,
            owner,
            agent,
            peer,
        }
    }

    async fn owner_blocks(&self) {
        let (owner, agent, peer) = (self.owner.user, self.agent.user, self.peer.user);
        let block = OwnerAction::Block;
        let svc = &self.world.svc;
        svc.resolve_request(owner, agent, peer, block)
            .await
            .unwrap();
    }

    async fn owner_lifts(&self) {
        let (owner, agent, peer) = (self.owner.user, self.agent.user, self.peer.user);
        let svc = &self.world.svc;
        svc.remove_agent_contact(owner, agent, peer).await.unwrap();
        assert_eq!(self.state().await, None);
    }

    async fn agent_blocks(&self) {
        let svc = &self.world.svc;
        svc.contact_block(self.agent.user, self.peer.user)
            .await
            .unwrap();
    }

    async fn agent_lifts(&self, peer: UserId) -> DomainResult<()> {
        self.world.svc.contact_unblock(self.agent.user, peer).await
    }

    async fn state(&self) -> Option<ContactState> {
        let svc = &self.world.svc;
        svc.contact_state(self.agent.user, self.peer.user)
            .await
            .unwrap()
    }

    /// A block as a version before 0.1.19 stored it: nobody noted who set it.
    async fn block_without_a_note(&self, peer: UserId) {
        let mut tx = self.world.store.begin().await.unwrap();
        tx.put_contact(self.agent.user, peer, ContactState::Blocked)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn stays_the_owners(&self) {
        assert_eq!(self.state().await, Some(ContactState::Blocked));
        let lifted = self.agent_lifts(self.peer.user).await;
        assert_eq!(lifted, Err(DomainError::OwnerDecides));
        assert_eq!(self.state().await, Some(ContactState::Blocked));
    }
}

async fn only_the_owner_lifts_the_owners_block<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    blocks.owner_blocks().await;
    blocks.world.notifier.take();
    blocks.stays_the_owners().await;
    assert_eq!(blocks.world.notifier.take(), [], "nothing changed");
    blocks.owner_lifts().await;
    // Nothing is left of it: the next block is the agent's own.
    blocks.agent_blocks().await;
    assert_eq!(blocks.agent_lifts(blocks.peer.user).await, Ok(()));
    assert_eq!(blocks.state().await, None);
}

async fn an_agent_lifts_its_own_block_and_so_does_its_owner<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    blocks.agent_blocks().await;
    assert_eq!(blocks.agent_lifts(blocks.peer.user).await, Ok(()));
    assert_eq!(blocks.state().await, None);
    blocks.agent_blocks().await;
    blocks.owner_lifts().await;
}

async fn a_block_of_the_owner_holds_over_the_agents_own<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    let (agent, peer) = (blocks.agent.user, blocks.peer.user);
    let svc = &blocks.world.svc;
    svc.contact_request(agent, peer).await.unwrap();
    blocks.agent_blocks().await;
    blocks.owner_blocks().await;
    blocks.stays_the_owners().await;
    let seen = svc.visible_users(agent, &[peer]).await.unwrap();
    assert_eq!(seen, [peer], "the agent saw them when it blocked them");
}

async fn nothing_an_agent_or_the_other_side_does_takes_the_owners_block<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    let (owner, agent, peer) = (blocks.owner.user, blocks.agent.user, blocks.peer.user);
    let svc = &blocks.world.svc;
    svc.set_agent_policy(owner, agent, AgentPolicy::AutoAny)
        .await
        .unwrap();
    let invite = svc
        .create_invite(peer, TimeDelta::hours(1), 1)
        .await
        .unwrap();
    blocks.owner_blocks().await;

    blocks.agent_blocks().await;
    blocks.stays_the_owners().await;
    let asked = svc.contact_request(agent, peer).await;
    assert_eq!(asked, Err(DomainError::Blocked));
    let accepted = svc.contact_accept(agent, peer).await;
    assert_eq!(accepted, Err(DomainError::OwnerDecides));
    let declined = svc.contact_decline(agent, peer).await;
    assert_eq!(declined, Err(DomainError::OwnerDecides));
    let redeemed = svc.redeem_invite(agent, &invite.code).await;
    assert_eq!(redeemed, Err(DomainError::Blocked));
    let asked = svc.contact_request(peer, agent).await;
    assert_eq!(asked, Err(DomainError::ContactUnavailable));
    svc.contact_block(peer, agent).await.unwrap();
    svc.contact_unblock(peer, agent).await.unwrap();
    svc.enroll_agent(owner, agent).await.unwrap();
    blocks.stays_the_owners().await;
}

async fn a_block_that_nobody_noted_counts_as_the_owners<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    blocks.block_without_a_note(blocks.peer.user).await;
    blocks.stays_the_owners().await;
    blocks.agent_blocks().await;
    blocks.stays_the_owners().await;
    blocks.owner_lifts().await;
}

/// The owner cannot have set it, and has no way to lift it.
async fn an_agent_lifts_a_block_of_its_owner<B: Backend>(backend: &B) {
    let blocks = Blocks::new(backend).await;
    let owner = blocks.owner.user;
    blocks.block_without_a_note(owner).await;
    assert_eq!(blocks.agent_lifts(owner).await, Ok(()));
    let state = blocks.world.svc.contact_state(blocks.agent.user, owner);
    assert_eq!(state.await, Ok(None));
}

async fn people_lift_their_blocks_noted_or_not<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (one, other) = (world.person().await.user, world.person().await.user);
    let mut tx = world.store.begin().await.unwrap();
    tx.put_contact(one, other, ContactState::Blocked)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for (from, to) in [(one, other), (other, one)] {
        world.svc.contact_block(from, to).await.unwrap();
        assert_eq!(world.svc.contact_unblock(from, to).await, Ok(()));
        assert_eq!(world.svc.contact_state(from, to).await, Ok(None));
    }
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        only_the_owner_lifts_the_owners_block,
        an_agent_lifts_its_own_block_and_so_does_its_owner,
        a_block_of_the_owner_holds_over_the_agents_own,
        nothing_an_agent_or_the_other_side_does_takes_the_owners_block,
        a_block_that_nobody_noted_counts_as_the_owners,
        an_agent_lifts_a_block_of_its_owner,
        people_lift_their_blocks_noted_or_not,
    ]
}
