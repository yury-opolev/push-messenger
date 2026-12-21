//! An owner stops their agent's chat with somebody and allows it again.

use push_audit::record::system::{ContactChange, Decider};
use push_domain::validation::ValidationError;
use push_domain::{
    ContactState, ConversationId, DomainError, DomainResult, MessageRef, OutgoingError,
    OutgoingPolicy, OutgoingPolicyChange, OutgoingState, StopTx, Store, Tx, UserId,
};

use super::audit::{audited, records};
use super::audit_system::{contact_steps, step, system_only};
use crate::world::{Person, World, delete, edit, text};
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

/// What a new message from `from` answers.
async fn sent<S: Store + Clone>(
    world: &World<S>,
    from: &Person,
    chat: ConversationId,
) -> Result<(), DomainError> {
    let sent = world.svc.send_text(text(from, chat, "hello")).await;
    sent.map(|_| ())
}

/// Neither side writes in `chat` or opens it.
async fn assert_closed<S: Store + Clone>(
    world: &World<S>,
    chat: ConversationId,
    a: &Person,
    b: &Person,
) {
    for (me, peer) in [(a, b), (b, a)] {
        assert_eq!(sent(world, me, chat).await, Err(DomainError::NotContact));
        assert_eq!(
            world.svc.open_direct(me.user, peer.user).await,
            Err(DomainError::NotContact)
        );
    }
}

async fn a_stopped_pair_cannot_write<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let person = world.person().await;
    let chat = world.direct_chat(&agent, &person).await;
    let from_agent = world.send(&agent, chat, "from the agent").await;
    let from_person = world.send(&person, chat, "from the person").await;
    stop(&world, &owner, &agent, &person).await;

    assert_closed(&world, chat, &agent, &person).await;
    for (author, receipt) in [(&agent, from_agent), (&person, from_person)] {
        let target = || MessageRef::Id(receipt.message_id);
        assert_eq!(
            world
                .svc
                .edit_text(edit(author, chat, target(), "changed"))
                .await,
            Err(DomainError::NotContact)
        );
        assert_eq!(
            world
                .svc
                .delete_message(delete(author, chat, target()))
                .await,
            Err(DomainError::NotContact)
        );
    }
    assert_eq!(world.conversation(chat).await.last_seq, 2);
}

async fn a_stopped_pair_cannot_open_a_new_chat<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let person = world.person().await;
    world.befriend(&agent, &person).await;
    stop(&world, &owner, &agent, &person).await;
    for (me, peer) in [(&agent, &person), (&person, &agent)] {
        assert_eq!(
            world.svc.open_direct(me.user, peer.user).await,
            Err(DomainError::NotContact)
        );
    }
}

async fn allowing_again_restores_the_chat<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let person = world.person().await;
    let chat = world.direct_chat(&agent, &person).await;
    stop(&world, &owner, &agent, &person).await;
    assert_closed(&world, chat, &agent, &person).await;

    allow(&world, &owner, &agent, &person).await;
    for (me, peer) in [(&agent, &person), (&person, &agent)] {
        assert_eq!(sent(&world, me, chat).await, Ok(()));
        assert_eq!(
            world.svc.open_direct(me.user, peer.user).await,
            Ok(chat),
            "the same chat, with no new request"
        );
    }
}

async fn a_stop_outlives_the_contact<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let person = world.person().await;
    let chat = world.direct_chat(&agent, &person).await;
    stop(&world, &owner, &agent, &person).await;
    world
        .svc
        .remove_agent_contact(owner.user, agent.user, person.user)
        .await
        .unwrap();
    world.befriend(&agent, &person).await;
    assert_accepted(&world, &agent, &person).await;
    assert_closed(&world, chat, &agent, &person).await;
}

/// `me` can neither make a group with `peer` nor add them to a group of its own.
async fn assert_cannot_group<S: Store + Clone>(world: &World<S>, me: &Person, peer: &Person) {
    let svc = &world.svc;
    assert_eq!(
        svc.create_group(me.user, "New", &[peer.user]).await,
        Err(DomainError::NotContact)
    );
    let own = svc.create_group(me.user, "Own", &[]).await.unwrap();
    assert_eq!(
        svc.add_members(me.user, own, &[peer.user]).await,
        Err(DomainError::NotContact)
    );
    assert_eq!(world.member(own, peer).await, None);
}

async fn a_shared_group_goes_on<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let groups = OutgoingPolicyChange {
        groups: Some(OutgoingPolicy::Allowed),
        ..OutgoingPolicyChange::default()
    };
    world
        .svc
        .set_outgoing_policy(owner.user, agent.user, groups)
        .await
        .unwrap();
    let [person, third] = [world.person().await, world.person().await];
    world.befriend(&agent, &person).await;
    world.befriend(&agent, &third).await;
    world.befriend(&third, &person).await;
    let both = [agent.user, person.user];
    let shared = world
        .svc
        .create_group(third.user, "Shared", &both)
        .await
        .unwrap();
    stop(&world, &owner, &agent, &person).await;

    assert_eq!(sent(&world, &agent, shared).await, Ok(()));
    assert_eq!(sent(&world, &person, shared).await, Ok(()));
    assert_cannot_group(&world, &agent, &person).await;
    assert_cannot_group(&world, &person, &agent).await;

    let by_third = world
        .svc
        .create_group(third.user, "By a third", &[agent.user])
        .await
        .unwrap();
    world
        .svc
        .add_members(third.user, by_third, &[person.user])
        .await
        .unwrap();
    assert_eq!(sent(&world, &agent, by_third).await, Ok(()));
    assert_eq!(sent(&world, &person, by_third).await, Ok(()));
}

async fn a_stop_is_recorded_once<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let sibling = world.free_agent(&owner).await;
    let person = world.person().await;
    // Nothing is stopped yet, so this changes nothing.
    allow(&world, &owner, &agent, &person).await;
    for peer in [&person, &sibling] {
        stop(&world, &owner, &agent, peer).await;
        stop(&world, &owner, &agent, peer).await;
        allow(&world, &owner, &agent, peer).await;
        allow(&world, &owner, &agent, peer).await;
    }

    let by_owner = Some(Decider::Owner);
    let steps = contact_steps(&records(&world).await);
    assert_eq!(
        steps,
        [
            (agent.user, step(ContactChange::Stopped, &person, by_owner)),
            (agent.user, step(ContactChange::Allowed, &person, by_owner)),
            (agent.user, step(ContactChange::Stopped, &sibling, by_owner)),
            (agent.user, step(ContactChange::Allowed, &sibling, by_owner)),
        ]
    );
}

/// The id of the action a held call of the agent waits as.
fn held<T: std::fmt::Debug>(result: DomainResult<T>) -> uuid::Uuid {
    match result {
        Err(DomainError::WaitingForOwner { action_id }) => action_id,
        other => panic!("expected to wait for the owner, got {other:?}"),
    }
}

/// A held chat, group and invite of a pair that is stopped meanwhile end `Failed` with
/// `not_contact` when the owner approves them: the approval is no way round a stop.
async fn approving_a_held_action_of_a_stopped_pair_is_refused<B: Backend>(backend: &B) {
    let (world, owner, agent) = owned(backend).await;
    let [chat_peer, group_peer, invited, member] = [
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    ];
    for person in [&chat_peer, &group_peer, &invited, &member] {
        world.befriend(&agent, person).await;
    }
    let policy = |groups| OutgoingPolicyChange {
        chats: Some(OutgoingPolicy::Ask),
        groups: Some(groups),
        ..OutgoingPolicyChange::default()
    };
    let set = |groups| {
        world
            .svc
            .set_outgoing_policy(owner.user, agent.user, policy(groups))
    };
    set(OutgoingPolicy::Allowed).await.unwrap();
    let group = world
        .svc
        .create_group(agent.user, "Team", &[member.user])
        .await
        .unwrap();
    set(OutgoingPolicy::Ask).await.unwrap();
    let held_chat = held(world.svc.open_direct(agent.user, chat_peer.user).await);
    let held_group = held(
        world
            .svc
            .create_group(agent.user, "Other", &[group_peer.user])
            .await,
    );
    let held_invite = held(
        world
            .svc
            .add_members(agent.user, group, &[invited.user])
            .await,
    );
    for peer in [&chat_peer, &group_peer, &invited] {
        stop(&world, &owner, &agent, peer).await;
    }
    for action in [held_chat, held_group, held_invite] {
        let failed = world
            .svc
            .approve_outgoing(owner.user, agent.user, action)
            .await
            .unwrap();
        assert_eq!(failed.state, OutgoingState::Failed);
        assert_eq!(failed.error, Some(OutgoingError::NotContact));
    }
    for peer in [&chat_peer, &group_peer] {
        let listed = world.svc.list_conversations(peer.user, None).await;
        assert!(listed.unwrap().is_empty(), "no chat or group was opened");
    }
    assert_eq!(world.member(group, &invited).await, None);
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        one_owner_of_both_agents_stops_both,
        two_owners_stop_the_same_chat,
        a_stop_leaves_the_contacts_alone,
        only_the_owner_stops,
        an_agent_that_is_deleted_leaves_no_stop,
        a_stopped_pair_cannot_write,
        a_stopped_pair_cannot_open_a_new_chat,
        allowing_again_restores_the_chat,
        a_stop_outlives_the_contact,
        a_shared_group_goes_on,
        a_stop_is_recorded_once,
        approving_a_held_action_of_a_stopped_pair_is_refused,
    ]
}
