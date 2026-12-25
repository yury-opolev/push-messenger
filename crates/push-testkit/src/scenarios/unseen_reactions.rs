//! The unseen reaction of a chat: what counts, how it is seen, and who hears of that.

use push_domain::{
    ConversationId, DomainError, Event, MAX_UNSEEN_REACTIONS, MessageId, MessageRef, Reaction,
    ReactionChangeId, SetReaction, Store, UserId,
};

use crate::{Backend, Case, Person, World, case_list, delete};

const THUMB: &str = "\u{1f44d}";
const HEART: &str = "\u{2764}\u{fe0f}";

/// Sets the reaction of `by`; an empty `emoji` removes it.
async fn react<S: Store + Clone>(
    world: &World<S>,
    by: &Person,
    (chat, message): (ConversationId, MessageId),
    emoji: &str,
) -> Reaction {
    let command = SetReaction {
        user: by.user,
        change: ReactionChangeId::new(),
        conversation: chat,
        message,
        emoji: Some(emoji.to_owned()).filter(|emoji| !emoji.is_empty()),
    };
    world.svc.set_reaction(command).await.unwrap()
}

async fn unseen<S: Store + Clone>(
    world: &World<S>,
    user: UserId,
    chat: ConversationId,
) -> Option<Reaction> {
    let found = world.svc.unseen_reactions(user, &[chat]).await;
    found.unwrap().remove(&chat).map(|unseen| unseen.latest)
}

/// How many reactions `user` has not seen in `chat`; 0 when none is listed.
async fn count<S: Store + Clone>(world: &World<S>, user: UserId, chat: ConversationId) -> u32 {
    let found = world.svc.unseen_reactions(user, &[chat]).await;
    let unseen = found.unwrap().remove(&chat);
    unseen.map_or(0, |unseen| {
        assert!(unseen.count > 0, "a listed chat has one");
        unseen.count
    })
}

/// Alice and Bob, their chat, and a message of Alice's in it.
async fn chat<B: Backend>(
    backend: &B,
) -> (World<B::Store>, Person, Person, (ConversationId, MessageId)) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let id = world.direct_chat(&alice, &bob).await;
    let message = world.send(&alice, id, "hi").await.message_id;
    world.notifier.take();
    (world, alice, bob, (id, message))
}

async fn the_latest_reaction_of_others_to_an_own_message_is_unseen<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    assert_eq!(unseen(&world, alice.user, id).await, None);
    let first = react(&world, &bob, target, THUMB).await;
    assert_eq!(unseen(&world, alice.user, id).await, Some(first.clone()));
    // Neither the own reaction nor one to a message of somebody else counts.
    react(&world, &alice, target, HEART).await;
    assert_eq!(unseen(&world, alice.user, id).await, Some(first));
    assert_eq!(unseen(&world, bob.user, id).await, None);

    let second = world.send(&alice, id, "again").await.message_id;
    let later = react(&world, &bob, (id, second), HEART).await;
    assert_eq!(unseen(&world, alice.user, id).await, Some(later));
}

async fn a_removed_reaction_and_a_deleted_message_leave_nothing_unseen<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    let first = react(&world, &bob, target, THUMB).await;
    let second = world.send(&alice, id, "again").await.message_id;
    react(&world, &bob, (id, second), HEART).await;
    react(&world, &bob, (id, second), "").await;
    assert_eq!(unseen(&world, alice.user, id).await, Some(first));

    let command = delete(&alice, id, MessageRef::Id(target.1));
    world.svc.delete_message(command).await.unwrap();
    assert_eq!(unseen(&world, alice.user, id).await, None);
}

async fn seeing_moves_forward_only_and_tells_the_own_devices<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    let first = react(&world, &bob, target, THUMB).await;
    let second = react(&world, &bob, target, HEART).await;
    world.notifier.take();
    let see = |rev| world.svc.see_reactions(alice.user, id, rev);
    let told = |rev| Event::ReactionsSeen {
        user: alice.user,
        conversation: id,
        rev,
    };

    see(first.rev).await.unwrap();
    assert_eq!(world.notifier.take(), [told(first.rev)]);
    assert_eq!(unseen(&world, alice.user, id).await, Some(second.clone()));
    see(second.rev).await.unwrap();
    assert_eq!(world.notifier.take(), [told(second.rev)]);
    assert_eq!(unseen(&world, alice.user, id).await, None);
    // The same again, an older one and nonsense move nothing.
    for rev in [second.rev, first.rev, 0, -1] {
        see(rev).await.unwrap();
    }
    assert_eq!(world.notifier.take(), []);
    assert_eq!(unseen(&world, alice.user, id).await, None);
}

/// A rev from the future must not hide the reactions that are still to come.
async fn nothing_is_seen_before_it_happened<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    world
        .svc
        .see_reactions(alice.user, id, i64::MAX)
        .await
        .unwrap();
    assert_eq!(world.notifier.take(), []);
    react(&world, &bob, target, THUMB).await;
    world
        .svc
        .see_reactions(alice.user, id, i64::MAX)
        .await
        .unwrap();
    let next = react(&world, &bob, target, HEART).await;
    assert_eq!(unseen(&world, alice.user, id).await, Some(next));
}

async fn only_a_current_member_sees_reactions<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (ann, ben) = (world.person().await, world.person().await);
    let group = world.group(&ann, &[&ben]).await;
    let message = world.send(&ben, group, "hi").await.message_id;
    let reaction = react(&world, &ann, (group, message), THUMB).await;
    assert_eq!(
        unseen(&world, ben.user, group).await,
        Some(reaction.clone())
    );
    world.svc.leave_group(ben.user, group).await.unwrap();
    assert_eq!(unseen(&world, ben.user, group).await, None);

    let stranger = world.person().await;
    for user in [ben.user, stranger.user] {
        let refused = world.svc.see_reactions(user, group, reaction.rev).await;
        assert_eq!(refused, Err(DomainError::NotMember));
    }
    // Back in the group, the person does not see the old message, so nothing is unseen.
    let added = world.svc.add_members(ann.user, group, &[ben.user]).await;
    added.unwrap();
    assert_eq!(unseen(&world, ben.user, group).await, None);
}

async fn each_person_and_message_counts_once<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (ann, ben, cem, dia) = (
        world.person().await,
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&ann, &[&ben, &cem, &dia]).await;
    let first = world.send(&ann, group, "one").await.message_id;
    assert_eq!(count(&world, ann.user, group).await, 0);
    for (by, expected) in [(&ben, 1), (&cem, 2), (&dia, 3)] {
        react(&world, by, (group, first), THUMB).await;
        assert_eq!(count(&world, ann.user, group).await, expected);
    }
    // Neither a changed emoji nor the own reaction adds one.
    react(&world, &ben, (group, first), HEART).await;
    react(&world, &ann, (group, first), HEART).await;
    assert_eq!(count(&world, ann.user, group).await, 3);
    // One person on several messages.
    for (text, expected) in [("two", 4), ("three", 5)] {
        let next = world.send(&ann, group, text).await.message_id;
        react(&world, &ben, (group, next), THUMB).await;
        assert_eq!(count(&world, ann.user, group).await, expected);
    }
    assert_eq!(count(&world, ben.user, group).await, 0);
    react(&world, &cem, (group, first), "").await;
    assert_eq!(count(&world, ann.user, group).await, 4);
    let command = delete(&ann, group, MessageRef::Id(first));
    world.svc.delete_message(command).await.unwrap();
    assert_eq!(count(&world, ann.user, group).await, 2);
}

async fn what_is_seen_counts_no_more_until_it_changes<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    let first = react(&world, &bob, target, THUMB).await;
    let second = world.send(&alice, id, "again").await.message_id;
    let last = react(&world, &bob, (id, second), THUMB).await;
    assert_eq!(count(&world, alice.user, id).await, 2);
    for (rev, left) in [(first.rev, 1), (last.rev, 0)] {
        let seen = world.svc.see_reactions(alice.user, id, rev).await;
        seen.unwrap();
        assert_eq!(count(&world, alice.user, id).await, left);
    }
    react(&world, &bob, target, HEART).await;
    assert_eq!(count(&world, alice.user, id).await, 1);
}

async fn more_than_a_hundred_count_as_a_hundred<B: Backend>(backend: &B) {
    let (world, alice, bob, target) = chat(backend).await;
    let id = target.0;
    let mut latest = react(&world, &bob, target, THUMB).await;
    for _ in 0..MAX_UNSEEN_REACTIONS {
        let next = world.send(&alice, id, "again").await.message_id;
        latest = react(&world, &bob, (id, next), THUMB).await;
    }
    assert_eq!(count(&world, alice.user, id).await, MAX_UNSEEN_REACTIONS);
    assert_eq!(unseen(&world, alice.user, id).await, Some(latest));
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        the_latest_reaction_of_others_to_an_own_message_is_unseen,
        a_removed_reaction_and_a_deleted_message_leave_nothing_unseen,
        seeing_moves_forward_only_and_tells_the_own_devices,
        nothing_is_seen_before_it_happened,
        only_a_current_member_sees_reactions,
        each_person_and_message_counts_once,
        what_is_seen_counts_no_more_until_it_changes,
        more_than_a_hundred_count_as_a_hundred,
    ]
}
