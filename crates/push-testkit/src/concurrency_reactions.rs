//! Reactions of one person from two devices at the same moment, and a reaction beside the
//! delete of its message. They need a store whose transactions run concurrently.

use std::collections::BTreeSet;
use std::sync::Arc;

use push_domain::{DomainError, MessageRef, ReactionChangeId, ReactionCursor, SetReaction};
use tokio::task::JoinSet;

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

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        choices_at_the_same_moment_end_in_one_state,
        a_delete_leaves_no_reaction_behind,
    ]
}
