use chrono::TimeDelta;
use push_domain::{
    Clock, ConversationId, ConversationSummary, DomainError, Event, Store, ValidationError,
};

use crate::{Backend, Case, Person, World, case_list};

async fn listing<S: Store>(
    world: &World<S>,
    person: &Person,
    include_hidden: bool,
) -> Vec<ConversationSummary> {
    world
        .svc
        .list_conversations_with(person.user, None, include_hidden)
        .await
        .unwrap()
}

/// `(conversation, hidden, peer_deleted)` of each listed conversation.
async fn flags<S: Store>(
    world: &World<S>,
    person: &Person,
    include_hidden: bool,
) -> Vec<(ConversationId, bool, bool)> {
    listing(world, person, include_hidden)
        .await
        .iter()
        .map(|summary| {
            (
                summary.conversation_id,
                summary.hidden,
                summary.peer_deleted,
            )
        })
        .collect()
}

async fn changed_since<S: Store>(
    world: &World<S>,
    person: &Person,
    since: chrono::DateTime<chrono::Utc>,
) -> Vec<(ConversationId, bool)> {
    world
        .svc
        .list_conversations_with(person.user, Some(since), true)
        .await
        .unwrap()
        .iter()
        .map(|summary| (summary.conversation_id, summary.hidden))
        .collect()
}

fn flags_event(person: &Person, chat: ConversationId, hidden: bool, peer_deleted: bool) -> Event {
    Event::ConversationFlags {
        user: person.user,
        conversation: chat,
        hidden,
        peer_deleted,
    }
}

async fn hiding_leaves_it_out_of_the_users_own_listing_only<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.notifier.take();

    world.svc.hide_conversation(alice.user, chat).await.unwrap();
    assert_eq!(
        world.notifier.take(),
        [flags_event(&alice, chat, true, false)]
    );
    assert!(flags(&world, &alice, false).await.is_empty());
    assert_eq!(flags(&world, &alice, true).await, [(chat, true, false)]);
    assert_eq!(flags(&world, &bob, false).await, [(chat, false, false)]);

    // Idempotent: nothing changes, nothing is published.
    world.svc.hide_conversation(alice.user, chat).await.unwrap();
    assert_eq!(world.notifier.take(), []);

    world
        .svc
        .unhide_conversation(alice.user, chat)
        .await
        .unwrap();
    assert_eq!(
        world.notifier.take(),
        [flags_event(&alice, chat, false, false)]
    );
    assert_eq!(flags(&world, &alice, false).await, [(chat, false, false)]);
    world
        .svc
        .unhide_conversation(alice.user, chat)
        .await
        .unwrap();
    assert_eq!(world.notifier.take(), []);
}

async fn only_a_member_hides_and_only_a_direct_conversation<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let chat = world.direct_chat(&alice, &bob).await;
    let dave = world.person().await;
    let group = world.group(&alice, &[&dave]).await;

    assert_eq!(
        world.svc.hide_conversation(carol.user, chat).await,
        Err(DomainError::NotMember)
    );
    assert_eq!(
        world.svc.hide_conversation(alice.user, group).await,
        Err(DomainError::Invalid(ValidationError::NotDirect))
    );
    assert_eq!(
        world
            .svc
            .unhide_conversation(alice.user, ConversationId::new())
            .await,
        Err(DomainError::ConversationNotFound)
    );
}

async fn a_new_message_shows_a_hidden_conversation_again<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.svc.hide_conversation(alice.user, chat).await.unwrap();
    world.notifier.take();

    world.send(&bob, chat, "still there?").await;
    let events = world.notifier.take();
    assert!(
        events.contains(&flags_event(&alice, chat, false, false)),
        "{events:?}"
    );
    assert_eq!(flags(&world, &alice, false).await, [(chat, false, false)]);

    // A message with nobody hiding it publishes no flags.
    world.send(&bob, chat, "again").await;
    assert!(
        !world
            .notifier
            .take()
            .iter()
            .any(|event| matches!(event, Event::ConversationFlags { .. }))
    );
}

async fn a_flag_change_counts_for_changed_since<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let chat = world.direct_chat(&alice, &bob).await;
    world.direct_chat(&alice, &carol).await;
    world.clock.advance(TimeDelta::minutes(10));
    let since = world.clock.now();
    world.clock.advance(TimeDelta::minutes(1));
    assert!(changed_since(&world, &alice, since).await.is_empty());

    world.svc.hide_conversation(alice.user, chat).await.unwrap();
    // The other conversation, unchanged, is not listed.
    assert_eq!(changed_since(&world, &alice, since).await, [(chat, true)]);
    // Hidden ones stay out of a listing without include_hidden, changed or not.
    assert!(
        world
            .svc
            .list_conversations_with(alice.user, Some(since), false)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn a_deleted_peer_is_flagged_and_its_peers_are_told<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let agent = world.person().await;
    let with_bob = world.direct_chat(&alice, &bob).await;
    let with_agent = world.direct_chat(&agent, &alice).await;
    let carol_agent = world.direct_chat(&carol, &agent).await;
    world
        .svc
        .hide_conversation(carol.user, carol_agent)
        .await
        .unwrap();
    world.clock.advance(TimeDelta::minutes(1));
    let since = world.clock.now();
    world.clock.advance(TimeDelta::minutes(1));
    world.notifier.take();

    world.svc.user_deleted(agent.user).await.unwrap();
    let mut events = world.notifier.take();
    events.sort_by_key(|event| format!("{event:?}"));
    let mut expected = vec![
        flags_event(&alice, with_agent, false, true),
        flags_event(&carol, carol_agent, true, true),
    ];
    expected.sort_by_key(|event| format!("{event:?}"));
    assert_eq!(events, expected);

    let mut alices = flags(&world, &alice, false).await;
    alices.sort();
    let mut expected = vec![(with_bob, false, false), (with_agent, false, true)];
    expected.sort();
    assert_eq!(alices, expected);
    assert_eq!(
        flags(&world, &carol, true).await,
        [(carol_agent, true, true)]
    );
    // The deletion counts as a change since before it.
    assert_eq!(
        world
            .svc
            .list_conversations_with(alice.user, Some(since), false)
            .await
            .unwrap()
            .iter()
            .map(|summary| summary.conversation_id)
            .collect::<Vec<_>>(),
        [with_agent]
    );

    // A repeated relay changes and publishes nothing.
    world.svc.user_deleted(agent.user).await.unwrap();
    assert_eq!(world.notifier.take(), []);
}

async fn a_deletion_of_an_unknown_user_is_recorded<B: Backend>(backend: &B) {
    use push_domain::Tx;
    let world = World::new(backend).await;
    let stranger = push_domain::UserId::new();
    world.svc.user_deleted(stranger).await.unwrap();
    world.svc.user_deleted(stranger).await.unwrap();
    assert_eq!(world.notifier.take(), []);
    let mut tx = world.store.begin().await.unwrap();
    assert!(tx.is_user_deleted(stranger).await.unwrap());
    tx.rollback().await.unwrap();
}

async fn deleting_an_agent_hides_every_direct_chat_and_replay_keeps_unhide<B: Backend>(
    backend: &B,
) {
    let world = World::new(backend).await;
    let (owner, alice) = (world.person().await, world.person().await);
    let agent = world.free_agent(&owner).await;
    world
        .svc
        .set_agent_policy(owner.user, agent.user, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    let first = world.svc.open_direct(agent.user, owner.user).await.unwrap();
    let second = world.direct_chat(&agent, &alice).await;
    world.notifier.take();
    world.svc.user_deleted(agent.user).await.unwrap();
    let events = world.notifier.take();
    for (person, chat) in [(&owner, first), (&alice, second)] {
        assert!(events.contains(&flags_event(person, chat, true, true)));
        assert!(flags(&world, person, false).await.is_empty());
        assert_eq!(flags(&world, person, true).await, [(chat, true, true)]);
    }
    world
        .svc
        .unhide_conversation(alice.user, second)
        .await
        .unwrap();
    world.notifier.take();
    world.svc.user_deleted(agent.user).await.unwrap();
    assert!(world.notifier.take().is_empty());
    assert_eq!(flags(&world, &alice, false).await, [(second, false, true)]);
    assert_eq!(
        world
            .svc
            .send_text(crate::text(&agent, first, "cannot return"))
            .await,
        Err(DomainError::NotAllowed),
    );
    assert!(flags(&world, &owner, false).await.is_empty());
}

async fn legacy_agent_deletion_repairs_direct_flags_and_group_membership<B: Backend>(backend: &B) {
    use push_domain::{Role, Tx};
    let world = World::new(backend).await;
    let (owner, alice, bob) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let agent = world.free_agent(&owner).await;
    world
        .svc
        .set_agent_policy(owner.user, agent.user, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    world
        .svc
        .set_outgoing_policy(
            owner.user,
            agent.user,
            push_domain::OutgoingPolicyChange {
                groups: Some(push_domain::OutgoingPolicy::Allowed),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let chat = world.direct_chat(&agent, &alice).await;
    world.befriend(&agent, &bob).await;
    let singleton = world
        .svc
        .create_group(agent.user, "Singleton", &[owner.user])
        .await
        .unwrap();
    let group = world
        .svc
        .create_group(agent.user, "History", &[alice.user, bob.user])
        .await
        .unwrap();
    let sent = world.send(&agent, group, "kept forever").await;
    let mut tx = world.store.begin().await.unwrap();
    tx.mark_user_deleted(agent.user, world.clock.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world.notifier.take();
    world.svc.user_deleted(agent.user).await.unwrap();
    assert_eq!(
        flags(&world, &alice, true)
            .await
            .iter()
            .find(|row| row.0 == chat),
        Some(&(chat, true, true))
    );
    assert!(!world.member(group, &agent).await.unwrap().is_current());
    assert!(!world.member(singleton, &agent).await.unwrap().is_current());
    assert_eq!(
        world.member(singleton, &owner).await.unwrap().role,
        Role::Admin
    );
    assert!(flags(&world, &owner, false).await.is_empty());
    assert_eq!(
        flags(&world, &owner, true).await,
        [(singleton, true, false)]
    );
    assert!(
        flags(&world, &alice, false)
            .await
            .iter()
            .any(|row| row.0 == group)
    );
    let mut tx = world.store.begin().await.unwrap();
    let entry = tx
        .entry_by_message_id(group, sent.message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.sender_id, agent.user);
    tx.rollback().await.unwrap();
    let history = world
        .svc
        .history(alice.user, group, None, 20)
        .await
        .unwrap();
    let system = crate::system_events(&history.entries);
    assert!(system.contains(&Some(push_domain::SystemEvent::MemberLeft {
        actor: agent.user
    })));
    let heir = alice.user.min(bob.user);
    assert!(
        system.contains(&Some(push_domain::SystemEvent::AdminPromoted {
            actor: agent.user,
            user: heir,
        }))
    );
    let former = world
        .svc
        .history(agent.user, group, None, 20)
        .await
        .unwrap();
    assert!(
        former
            .entries
            .iter()
            .any(|entry| entry.sender_id == agent.user && entry.message_id == sent.message_id)
    );
    let events = world.notifier.take();
    assert!(events.contains(&flags_event(&owner, singleton, true, false)));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::EntriesAvailable { .. }))
    );
    let before = world.conversation(group).await;
    world.svc.user_deleted(agent.user).await.unwrap();
    assert!(world.notifier.take().is_empty());
    assert_eq!(world.conversation(group).await, before);
}

async fn owner_chat_lists_mark_deleted_agent_peers<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let live = world.free_agent(&owner).await;
    let deleted = world.free_agent(&owner).await;
    world
        .svc
        .set_agent_policy(owner.user, deleted.user, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    world
        .svc
        .contact_request(live.user, deleted.user)
        .await
        .unwrap();
    let chat = world
        .svc
        .open_direct(live.user, deleted.user)
        .await
        .unwrap();
    world.svc.user_deleted(deleted.user).await.unwrap();
    let listed = world.svc.owner_conversations(owner.user, live.user).await;
    let listed = listed.unwrap();
    let row = listed.iter().find(|row| row.conversation_id == chat);
    let row = row.expect("the chat is listed");
    assert!(row.hidden && row.peer_deleted);
    assert_eq!(
        world
            .svc
            .owner_conversations(owner.user, deleted.user)
            .await,
        Err(DomainError::AgentNotFound)
    );
}

async fn a_tombstoned_agent_cannot_auto_unhide_before_relationship_cleanup<B: Backend>(
    backend: &B,
) {
    use push_domain::Tx;
    let world = World::new(backend).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let chat = world.svc.open_direct(agent.user, owner.user).await.unwrap();
    let sent = world.send(&agent, chat, "before").await;
    world.svc.hide_conversation(owner.user, chat).await.unwrap();
    let mut tx = world.store.begin().await.unwrap();
    tx.mark_user_deleted(agent.user, world.clock.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world.notifier.take();
    assert_eq!(
        world
            .svc
            .send_text(crate::text(&agent, chat, "after"))
            .await,
        Err(DomainError::NotAllowed),
    );
    assert!(world.notifier.take().is_empty());
    assert_eq!(flags(&world, &owner, true).await, [(chat, true, true)]);
    let entry = world.entry(chat, sent.message_id).await;
    assert_eq!(
        world
            .svc
            .send_text(push_domain::SendText {
                client_msg_id: entry.client_msg_id,
                ..crate::text(&agent, chat, "before")
            })
            .await
            .unwrap(),
        sent,
    );
}

async fn concurrent_agent_deletion_and_repair_leave_membership_once<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let owner = world.person().await;
    let agent = world.free_agent(&owner).await;
    let chat = world.svc.open_direct(owner.user, agent.user).await.unwrap();
    let group = world
        .svc
        .create_group(owner.user, "History", &[agent.user])
        .await
        .unwrap();
    let message = world.send(&agent, group, "kept").await;
    world.notifier.take();
    let (delivery, repair) = tokio::join!(
        world.svc.user_deleted(agent.user),
        world.svc.user_deleted(agent.user),
    );
    delivery.unwrap();
    repair.unwrap();
    let events = world.notifier.take();
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == flags_event(&owner, chat, true, true))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == flags_event(&owner, group, true, false))
            .count(),
        1
    );
    let history = world
        .svc
        .history(owner.user, group, None, 20)
        .await
        .unwrap();
    assert_eq!(
        crate::system_events(&history.entries)
            .into_iter()
            .filter(
                |event| *event == Some(push_domain::SystemEvent::MemberLeft { actor: agent.user })
            )
            .count(),
        1
    );
    assert!(
        history
            .entries
            .iter()
            .any(|entry| entry.message_id == message.message_id && entry.sender_id == agent.user)
    );
    assert_eq!(world.conversation(group).await.last_seq, 3);
    world
        .svc
        .unhide_conversation(owner.user, chat)
        .await
        .unwrap();
    world.svc.user_deleted(agent.user).await.unwrap();
    assert_eq!(world.conversation(group).await.last_seq, 3);
    assert_eq!(flags(&world, &owner, false).await, [(chat, false, true)]);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        hiding_leaves_it_out_of_the_users_own_listing_only,
        only_a_member_hides_and_only_a_direct_conversation,
        a_new_message_shows_a_hidden_conversation_again,
        a_flag_change_counts_for_changed_since,
        a_deleted_peer_is_flagged_and_its_peers_are_told,
        a_deletion_of_an_unknown_user_is_recorded,
        deleting_an_agent_hides_every_direct_chat_and_replay_keeps_unhide,
        legacy_agent_deletion_repairs_direct_flags_and_group_membership,
        owner_chat_lists_mark_deleted_agent_peers,
        a_tombstoned_agent_cannot_auto_unhide_before_relationship_cleanup,
        concurrent_agent_deletion_and_repair_leave_membership_once,
    ]
}
