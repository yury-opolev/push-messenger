//! Contact requests that are refused at once, and the pause of a sender who is refused often
//! (docs/contact-requests.md).

use chrono::TimeDelta;
use push_domain::{
    AgentPolicy, Clock, ContactRequestLimits, ContactState, DomainError, Event, OutgoingError,
    OutgoingPolicy, OutgoingPolicyChange, OutgoingState, Store, Tx, UserId,
};

use crate::{Backend, Case, Person, World, case_list};

const REFUSED: Result<ContactState, DomainError> = Err(DomainError::ContactUnavailable);
const WAITING: Result<ContactState, DomainError> = Ok(ContactState::RequestedOut);

/// A world that pauses a sender for 48 hours after `refused_max` refusals in 24 hours.
async fn pausing<B: Backend>(backend: &B, refused_max: u32) -> World<B::Store> {
    let World {
        svc,
        store,
        clock,
        notifier,
    } = World::new(backend).await;
    let limits = ContactRequestLimits {
        refused_max,
        period: TimeDelta::hours(24),
        pause: TimeDelta::hours(48),
    };
    World {
        svc: svc.with_contact_request_limits(limits),
        store,
        clock,
        notifier,
    }
}

/// `sender` asks an id that nobody has, `times` times.
async fn ask_nobody<S: Store + Clone>(world: &World<S>, sender: &Person, times: u32) {
    for _ in 0..times {
        let answer = world.svc.contact_request(sender.user, UserId::new()).await;
        assert_eq!(answer, REFUSED);
    }
}

/// Whether `sender` is paused, by asking somebody new.
async fn is_paused<S: Store + Clone>(world: &World<S>, sender: &Person) -> bool {
    let somebody = world.person().await;
    match world.svc.contact_request(sender.user, somebody.user).await {
        Err(DomainError::ContactRequestsPaused { .. }) => true,
        Ok(ContactState::RequestedOut) => false,
        other => panic!("paused or waiting, not {other:?}"),
    }
}

/// An agent of `owner` that refuses every request.
async fn closed_agent<S: Store + Clone>(world: &World<S>, owner: &Person) -> Person {
    let agent = world.free_agent(owner).await;
    let policy = AgentPolicy::RefuseAll;
    let set = world.svc.set_agent_policy(owner.user, agent.user, policy);
    set.await.unwrap();
    agent
}

async fn every_reason_gives_one_answer_and_stores_nothing<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (sender, blocker, gone) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let owner = world.person().await;
    let agent = closed_agent(&world, &owner).await;
    let block = world.svc.contact_block(blocker.user, sender.user);
    block.await.unwrap();
    world.svc.user_deleted(gone.user).await.unwrap();
    world.notifier.take();

    for target in [blocker.user, agent.user, gone.user, UserId::new()] {
        let answer = world.svc.contact_request(sender.user, target).await;
        assert_eq!(answer, REFUSED);
        assert_eq!(
            world.svc.visible_users(sender.user, &[target]).await,
            Ok(vec![])
        );
    }
    assert_eq!(world.svc.list_contacts(sender.user).await, Ok(vec![]));
    assert_eq!(world.notifier.take(), [], "nobody hears of it");
}

async fn an_agent_that_accepts_everybody_still_refuses_whom_it_blocked<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (sender, owner) = (world.person().await, world.person().await);
    let agent = world.free_agent(&owner).await;
    let open = world
        .svc
        .set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny);
    open.await.unwrap();
    let block = world.svc.contact_block(agent.user, sender.user);
    block.await.unwrap();

    let answer = world.svc.contact_request(sender.user, agent.user).await;

    assert_eq!(answer, REFUSED);
}

async fn a_block_ends_a_waiting_request_and_its_live_profile<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (sender, receiver) = (world.person().await, world.person().await);
    let (svc, sees) = (&world.svc, [receiver.user]);
    assert_eq!(
        svc.contact_request(sender.user, receiver.user).await,
        WAITING
    );
    assert_eq!(
        svc.visible_users(sender.user, &sees).await,
        Ok(sees.to_vec())
    );

    svc.contact_block(receiver.user, sender.user).await.unwrap();

    assert_eq!(svc.visible_users(sender.user, &sees).await, Ok(vec![]));
    assert_eq!(
        svc.contact_request(sender.user, receiver.user).await,
        REFUSED
    );
    svc.contact_unblock(receiver.user, sender.user)
        .await
        .unwrap();
    assert_eq!(
        svc.contact_state(receiver.user, sender.user).await,
        Ok(None)
    );
    assert_eq!(
        svc.contact_request(sender.user, receiver.user).await,
        WAITING
    );
}

async fn five_refusals_of_any_kind_pause_the_sender_for_two_days<B: Backend>(backend: &B) {
    let world = pausing(backend, 5).await;
    let sender = world.person().await;
    let (declines, blocks) = (world.person().await, world.person().await);
    for receiver in [&declines, &blocks] {
        let asked = world.svc.contact_request(sender.user, receiver.user);
        assert_eq!(asked.await, WAITING);
    }
    ask_nobody(&world, &sender, 3).await;
    let decline = world.svc.contact_decline(declines.user, sender.user);
    decline.await.unwrap();
    assert!(!is_paused(&world, &sender).await, "four do not pause");
    world.notifier.take();

    world.clock.advance(TimeDelta::hours(1));
    let block = world.svc.contact_block(blocks.user, sender.user);
    block.await.unwrap();

    let until = world.clock.now() + TimeDelta::hours(48);
    let started = Event::ContactRequestsPaused {
        user: sender.user,
        until,
        refused: 5,
    };
    assert!(world.notifier.take().contains(&started));
    let paused = Err(DomainError::ContactRequestsPaused {
        until,
        retry_after_s: 48 * 3_600,
    });
    let somebody = world.person().await;
    for target in [somebody.user, blocks.user, UserId::new()] {
        let answer = world.svc.contact_request(sender.user, target).await;
        assert_eq!(answer, paused, "the pause comes before every other answer");
    }
    world.clock.advance(TimeDelta::hours(48));
    assert!(!is_paused(&world, &sender).await);
}

async fn the_time_of_the_refusal_counts_and_old_ones_do_not<B: Backend>(backend: &B) {
    let world = pausing(backend, 5).await;
    let sender = world.person().await;
    let late = world.person().await;
    let asked = world.svc.contact_request(sender.user, late.user);
    assert_eq!(asked.await, WAITING);
    ask_nobody(&world, &sender, 1).await;
    world.clock.advance(TimeDelta::hours(24));
    ask_nobody(&world, &sender, 3).await;
    assert!(!is_paused(&world, &sender).await, "the first is too old");
    ask_nobody(&world, &sender, 1).await;
    assert!(!is_paused(&world, &sender).await);
    let decline = world.svc.contact_decline(late.user, sender.user);
    decline.await.unwrap();
    assert!(is_paused(&world, &sender).await, "declined today");
}

async fn an_accepted_request_changes_nothing<B: Backend>(backend: &B) {
    let world = pausing(backend, 3).await;
    let (sender, friend) = (world.person().await, world.person().await);
    ask_nobody(&world, &sender, 2).await;
    world.befriend(&sender, &friend).await;
    assert!(!is_paused(&world, &sender).await);
    ask_nobody(&world, &sender, 1).await;
    assert!(is_paused(&world, &sender).await);
}

async fn a_pause_is_not_extended_and_the_count_starts_again<B: Backend>(backend: &B) {
    let world = pausing(backend, 2).await;
    let (sender, slow) = (world.person().await, world.person().await);
    let asked = world.svc.contact_request(sender.user, slow.user);
    assert_eq!(asked.await, WAITING);
    ask_nobody(&world, &sender, 2).await;
    let until = world.svc.contact_requests_paused_until(sender.user).await;
    world.clock.advance(TimeDelta::hours(30));
    assert!(is_paused(&world, &sender).await);
    // Declined during the pause: it does not count either.
    let decline = world.svc.contact_decline(slow.user, sender.user);
    decline.await.unwrap();
    let still = world.svc.contact_requests_paused_until(sender.user).await;
    assert_eq!(still, until, "not longer");

    world.clock.advance(TimeDelta::hours(18));
    ask_nobody(&world, &sender, 1).await;
    assert!(!is_paused(&world, &sender).await, "one since the pause");
    ask_nobody(&world, &sender, 1).await;
    assert!(is_paused(&world, &sender).await);
}

async fn a_paused_person_still_accepts_invites_and_chats<B: Backend>(backend: &B) {
    let world = pausing(backend, 1).await;
    let (sender, friend, asks, asks_too, host) = (
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    );
    world.befriend(&sender, &friend).await;
    for other in [&asks, &asks_too] {
        let asked = world.svc.contact_request(other.user, sender.user);
        assert_eq!(asked.await, WAITING);
    }
    ask_nobody(&world, &sender, 1).await;
    assert!(is_paused(&world, &sender).await);

    let svc = &world.svc;
    svc.contact_accept(sender.user, asks.user).await.unwrap();
    let back = svc.contact_request(sender.user, asks_too.user).await;
    assert_eq!(back, Ok(ContactState::Accepted), "asking back accepts");
    let again = svc.contact_request(sender.user, friend.user).await;
    assert_eq!(again, Ok(ContactState::Accepted));
    let chat = svc.open_direct(sender.user, friend.user).await.unwrap();
    world.send(&sender, chat, "still here").await;
    let invite = svc.create_invite(host.user, TimeDelta::hours(1), 1);
    let code = invite.await.unwrap().code;
    svc.redeem_invite(sender.user, &code).await.unwrap();
    let met = svc.contact_state(sender.user, host.user).await;
    assert_eq!(met, Ok(Some(ContactState::Accepted)));
}

async fn an_operator_ends_a_pause_and_zero_turns_it_off<B: Backend>(backend: &B) {
    let world = pausing(backend, 2).await;
    let sender = world.person().await;
    assert_eq!(world.svc.end_contact_pause(sender.user).await, Ok(None));
    ask_nobody(&world, &sender, 2).await;
    let until = world.clock.now() + TimeDelta::hours(48);
    let ended = world.svc.end_contact_pause(sender.user).await;
    assert_eq!(ended, Ok(Some(until)));
    assert!(!is_paused(&world, &sender).await);
    ask_nobody(&world, &sender, 1).await;
    assert!(!is_paused(&world, &sender).await, "counted from zero");

    let off = pausing(backend, 0).await;
    let sender = off.person().await;
    ask_nobody(&off, &sender, 20).await;
    assert!(!is_paused(&off, &sender).await);
}

async fn a_paused_agent_asks_neither_people_nor_its_owner<B: Backend>(backend: &B) {
    let world = pausing(backend, 2).await;
    let (owner, person) = (world.person().await, world.person().await);
    let agent = world.free_agent(&owner).await;
    ask_nobody(&world, &agent, 2).await;
    assert!(is_paused(&world, &agent).await);
    let change = OutgoingPolicyChange {
        requests: Some(OutgoingPolicy::Ask),
        ..OutgoingPolicyChange::default()
    };
    let ask = world
        .svc
        .set_outgoing_policy(owner.user, agent.user, change);
    ask.await.unwrap();

    let answer = world.svc.contact_request(agent.user, person.user).await;

    assert!(matches!(
        answer,
        Err(DomainError::ContactRequestsPaused { .. })
    ));
    let waiting = world.svc.waiting_outgoing(owner.user, agent.user).await;
    assert_eq!(waiting, Ok(vec![]), "the owner is not asked");
    let until = world.svc.contact_requests_paused_until(agent.user).await;
    assert!(until.unwrap().is_some(), "the owner can see it");
    assert!(!is_paused(&world, &owner).await, "the owner is not paused");
}

/// The state and the error of `agent`'s request to `target` after its owner approved it.
async fn approved<S: Store + Clone>(
    world: &World<S>,
    (owner, agent): (&Person, &Person),
    target: UserId,
) -> (OutgoingState, Option<OutgoingError>) {
    let asked = world.svc.contact_request(agent.user, target).await;
    let Err(DomainError::WaitingForOwner { action_id }) = asked else {
        panic!("it waits for the owner, not {asked:?}");
    };
    let approve = world
        .svc
        .approve_outgoing(owner.user, agent.user, action_id);
    let action = approve.await.unwrap();
    (action.state, action.error)
}

async fn an_approved_request_can_be_refused_and_counts<B: Backend>(backend: &B) {
    let world = pausing(backend, 2).await;
    let (owner, person) = (world.person().await, world.person().await);
    let agent = world.agent(&owner).await;
    let pair = (&owner, &agent);
    let not_allowed = (OutgoingState::Failed, Some(OutgoingError::NotAllowed));
    // One more waits while the agent is paused.
    let early = world.svc.contact_request(agent.user, person.user).await;
    let Err(DomainError::WaitingForOwner { action_id }) = early else {
        panic!("it waits for the owner, not {early:?}");
    };

    for _ in 0..2 {
        assert_eq!(approved(&world, pair, UserId::new()).await, not_allowed);
    }

    let until = world.svc.contact_requests_paused_until(agent.user).await;
    assert!(until.unwrap().is_some());
    let approve = world
        .svc
        .approve_outgoing(owner.user, agent.user, action_id);
    let action = approve.await.unwrap();
    assert_eq!(
        (action.state, action.error),
        (OutgoingState::Failed, Some(OutgoingError::RateLimited))
    );
}

async fn the_sweep_removes_requests_that_an_older_version_hid<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (sender, blocker, refusing, asked) = (
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let block = world.svc.contact_block(blocker.user, sender.user);
    block.await.unwrap();
    let ordinary = world.svc.contact_request(sender.user, asked.user);
    assert_eq!(ordinary.await, WAITING);
    let mut tx = world.store.begin().await.unwrap();
    for hidden in [&blocker, &refusing] {
        tx.put_contact(sender.user, hidden.user, ContactState::RequestedOut)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    world.notifier.take();

    assert_eq!(world.svc.sweep_requests().await, Ok(2));
    assert_eq!(world.svc.sweep_requests().await, Ok(0));

    assert_eq!(world.notifier.take(), [], "quietly");
    let left = world.svc.list_contacts(sender.user).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].user_id, asked.user);
    let blocked = world.svc.contact_state(blocker.user, sender.user).await;
    assert_eq!(blocked, Ok(Some(ContactState::Blocked)));
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        every_reason_gives_one_answer_and_stores_nothing,
        an_agent_that_accepts_everybody_still_refuses_whom_it_blocked,
        a_block_ends_a_waiting_request_and_its_live_profile,
        five_refusals_of_any_kind_pause_the_sender_for_two_days,
        the_time_of_the_refusal_counts_and_old_ones_do_not,
        an_accepted_request_changes_nothing,
        a_pause_is_not_extended_and_the_count_starts_again,
        a_paused_person_still_accepts_invites_and_chats,
        an_operator_ends_a_pause_and_zero_turns_it_off,
        a_paused_agent_asks_neither_people_nor_its_owner,
        an_approved_request_can_be_refused_and_counts,
        the_sweep_removes_requests_that_an_older_version_hid,
    ]
}
