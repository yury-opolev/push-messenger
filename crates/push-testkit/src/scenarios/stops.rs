//! An owner stops their agent's chat with somebody and allows it again.

use push_domain::validation::ValidationError;
use push_domain::{ContactState, DomainError, StopTx, Store, Tx, UserId};

use crate::world::{Person, World};
use crate::{Backend, Case, case_list};

/// An owner and one agent of theirs.
async fn owned<B: Backend>(backend: &B) -> (World<B::Store>, Person, Person) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    (world, owner, agent)
}

async fn stop<S: Store + Clone>(world: &World<S>, owner: &Person, agent: &Person, peer: &Person) {
    world
        .svc
        .stop_agent_peer(owner.user, agent.user, peer.user)
        .await
        .unwrap();
}

async fn allow<S: Store + Clone>(world: &World<S>, owner: &Person, agent: &Person, peer: &Person) {
    world
        .svc
        .allow_agent_peer(owner.user, agent.user, peer.user)
        .await
        .unwrap();
}

async fn stops<S: Store + Clone>(world: &World<S>, owner: &Person, agent: &Person) -> Vec<UserId> {
    world.svc.agent_stops(owner.user, agent.user).await.unwrap()
}

/// Whether the store holds a stop between the two, in either direction.
async fn is_stopped<S: Store + Clone>(world: &World<S>, a: UserId, b: UserId) -> bool {
    let mut tx = world.store.begin().await.unwrap();
    let stopped = tx.is_stopped(a, b).await.unwrap();
    tx.rollback().await.unwrap();
    stopped
}

async fn one_owner_of_both_agents_stops_both<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let sibling = world.free_agent(&owner).await;
    stop(&world, &owner, &agent, &sibling).await;
    // A second stop changes nothing.
    stop(&world, &owner, &agent, &sibling).await;
    assert_eq!(stops(&world, &owner, &agent).await, [sibling.user]);
    assert_eq!(stops(&world, &owner, &sibling).await, [agent.user]);

    allow(&world, &owner, &sibling, &agent).await;
    assert_eq!(stops(&world, &owner, &agent).await, []);
    assert_eq!(stops(&world, &owner, &sibling).await, []);
    // Allowing what is not stopped is fine.
    allow(&world, &owner, &sibling, &agent).await;
}

async fn two_owners_stop_the_same_chat<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let other_owner = world.person().await;
    let other = world.free_agent(&other_owner).await;
    stop(&world, &owner, &agent, &other).await;
    assert_eq!(
        stops(&world, &other_owner, &other).await,
        [],
        "another owner's agent gets no stop of its own"
    );
    stop(&world, &other_owner, &other, &agent).await;

    allow(&world, &owner, &agent, &other).await;
    assert_eq!(stops(&world, &owner, &agent).await, []);
    assert_eq!(stops(&world, &other_owner, &other).await, [agent.user]);
    assert!(is_stopped(&world, agent.user, other.user).await);

    allow(&world, &other_owner, &other, &agent).await;
    assert!(!is_stopped(&world, agent.user, other.user).await);
}

async fn a_stop_leaves_the_contacts_alone<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let person = world.person().await;
    world.befriend(&agent, &person).await;
    world.notifier.take();
    stop(&world, &owner, &agent, &person).await;
    assert_accepted(&world, &agent, &person).await;
    allow(&world, &owner, &agent, &person).await;
    assert_accepted(&world, &agent, &person).await;
    assert_eq!(world.notifier.take(), [], "nobody is told");
}

async fn assert_accepted<S: Store + Clone>(world: &World<S>, a: &Person, b: &Person) {
    for (me, peer) in [(a, b), (b, a)] {
        assert_eq!(
            world.svc.contact_state(me.user, peer.user).await,
            Ok(Some(ContactState::Accepted))
        );
    }
}

/// What stopping and allowing both answer.
async fn both<S: Store + Clone>(
    world: &World<S>,
    owner: UserId,
    agent: UserId,
    peer: UserId,
) -> [Result<(), DomainError>; 2] {
    [
        world.svc.stop_agent_peer(owner, agent, peer).await,
        world.svc.allow_agent_peer(owner, agent, peer).await,
    ]
}

async fn only_the_owner_stops<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let [stranger, person] = [world.person().await, world.person().await];
    let not_found = || Err(DomainError::AgentNotFound);
    for caller in [stranger.user, agent.user] {
        assert_eq!(
            both(&world, caller, agent.user, person.user).await,
            [not_found(), not_found()]
        );
        assert_eq!(
            world.svc.agent_stops(caller, agent.user).await,
            Err(DomainError::AgentNotFound)
        );
    }
    let not_allowed = || Err(DomainError::NotAllowed);
    assert_eq!(
        both(&world, owner.user, agent.user, owner.user).await,
        [not_allowed(), not_allowed()]
    );
    let self_target = || Err(ValidationError::SelfTarget.into());
    assert_eq!(
        both(&world, owner.user, agent.user, agent.user).await,
        [self_target(), self_target()]
    );
    let unknown = UserId::new();
    stop_unknown(&world, &owner, &agent, unknown).await;
    assert_eq!(stops(&world, &owner, &agent).await, []);
}

async fn stop_unknown<S: Store + Clone>(
    world: &World<S>,
    owner: &Person,
    agent: &Person,
    unknown: UserId,
) {
    assert_eq!(
        both(world, owner.user, agent.user, unknown).await,
        [Ok(()), Ok(())]
    );
    assert_eq!(
        world
            .svc
            .stop_agent_peer(owner.user, agent.user, unknown)
            .await,
        Ok(())
    );
    assert!(!is_stopped(world, agent.user, unknown).await);
}

async fn an_agent_that_is_deleted_leaves_no_stop<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let other_owner = world.person().await;
    let other = world.free_agent(&other_owner).await;
    let person = world.person().await;
    stop(&world, &owner, &agent, &person).await;
    stop(&world, &owner, &agent, &other).await;
    stop(&world, &other_owner, &other, &agent).await;
    stop(&world, &other_owner, &other, &person).await;

    world.svc.user_deleted(agent.user).await.unwrap();
    assert!(!is_stopped(&world, agent.user, person.user).await);
    assert!(!is_stopped(&world, agent.user, other.user).await);
    assert_eq!(
        stops(&world, &other_owner, &other).await,
        [person.user],
        "stops that do not name the deleted agent stay"
    );

    // A stop that comes after the deletion stores nothing, on either side.
    assert_eq!(
        world
            .svc
            .stop_agent_peer(owner.user, agent.user, person.user)
            .await,
        Err(DomainError::AgentNotFound)
    );
    stop(&world, &other_owner, &other, &agent).await;
    assert!(!is_stopped(&world, agent.user, person.user).await);
    assert!(!is_stopped(&world, agent.user, other.user).await);
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        one_owner_of_both_agents_stops_both,
        two_owners_stop_the_same_chat,
        a_stop_leaves_the_contacts_alone,
        only_the_owner_stops,
        an_agent_that_is_deleted_leaves_no_stop,
    ]
}
