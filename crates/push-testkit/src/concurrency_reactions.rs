//! Reactions of one person from two devices at the same moment, and a reaction beside the
//! delete of its message. They need a store whose transactions run concurrently.

use std::collections::BTreeSet;
use std::sync::Arc;

use std::time::Duration;

use push_domain::{
    DomainError, MessageRef, ReactionChangeId, ReactionCursor, ReactionTx, SetReaction, Store, Tx,
};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::{Backend, Case, World, case_list, delete};

async fn choices_at_the_same_moment_end_in_one_state<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let message = world.send(&alice, chat, "hi").await.message_id;
    let mut choices = JoinSet::new();
    for emoji in ["\u{1f44d}", "\u{1f600}", "\u{1f389}", "\u{1f680}"] {
        let world = Arc::clone(&world);
        choices.spawn(async move {
            let command = SetReaction {
                user: bob.user,
                change: ReactionChangeId::new(),
                conversation: chat,
                message,
                emoji: Some(emoji.to_owned()),
            };
            world.svc.set_reaction(command).await.unwrap()
        });
    }
    let answers = choices.join_all().await;
    let revs: BTreeSet<i64> = answers.iter().map(|answer| answer.rev).collect();
    assert_eq!(revs, BTreeSet::from([1, 2, 3, 4]), "each its own rev");
    let start = ReactionCursor {
        conversation: chat,
        rev: 0,
    };
    let stored = world.svc.sync_reactions(alice.user, &[start]).await;
    let last = answers.into_iter().max_by_key(|answer| answer.rev);
    assert_eq!(stored.unwrap().changes, Vec::from_iter(last));
}

async fn a_delete_leaves_no_reaction_behind<B: Backend>(backend: &B) {
    let world = Arc::new(World::new(backend).await);
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    for _ in 0..8 {
        let message = world.send(&alice, chat, "hi").await.message_id;
        let command = SetReaction {
            user: bob.user,
            change: ReactionChangeId::new(),
            conversation: chat,
            message,
            emoji: Some("\u{1f44d}".to_owned()),
        };
        let erase = delete(&alice, chat, MessageRef::Id(message));
        let (reacted, erased) = tokio::join!(
            world.svc.set_reaction(command),
            world.svc.delete_message(erase)
        );
        erased.unwrap();
        assert!(matches!(reacted, Ok(_) | Err(DomainError::AlreadyDeleted)));
        let entry = world.entry(chat, message).await;
        let found = world.svc.reactions_for_entries(&[entry]).await.unwrap();
        assert!(found.is_empty());
    }
}

/// The registration holds the user's lock when it names the conversation, and a reaction takes
/// the two in the other order. So the conversation lock must let the registration through.
async fn a_new_device_does_not_wait_for_a_reaction<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let mut reacting = world.store.begin().await.unwrap();
    reacting.lock_conversation(chat).await.unwrap();
    let registered = timeout(Duration::from_secs(10), world.add_device(&bob)).await;
    assert!(registered.is_ok(), "the registration waits for the lock");
    reacting.rollback().await.unwrap();
}

async fn a_reaction_waits_for_the_conversation<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let message = world.send(&alice, chat, "hi").await.message_id;
    let mut other = world.store.begin().await.unwrap();
    other.lock_conversation(chat).await.unwrap();
    let command = SetReaction {
        user: bob.user,
        change: ReactionChangeId::new(),
        conversation: chat,
        message,
        emoji: Some("\u{1f44d}".to_owned()),
    };
    let mut reaction = Box::pin(world.svc.set_reaction(command));
    let early = timeout(Duration::from_millis(500), &mut reaction).await;
    assert!(early.is_err(), "it did not wait: {early:?}");
    other.rollback().await.unwrap();
    assert_eq!(reaction.await.unwrap().rev, 1);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_new_device_does_not_wait_for_a_reaction,
        a_reaction_waits_for_the_conversation,
        choices_at_the_same_moment_end_in_one_state,
        a_delete_leaves_no_reaction_behind,
    ]
}
