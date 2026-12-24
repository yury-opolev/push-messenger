//! Emoji reactions: who may react, what the others hear, retries, catching up, and the limit
//! between agents.

use chrono::TimeDelta;
use push_domain::{
    AgentChatLimits, ConversationId, DomainError, DomainResult, Entry, EntryKind, Event,
    MAX_REACTION_CHANGES, MessageId, MessageRef, Reaction, ReactionChangeId, ReactionCursor,
    SendReceipt, SetReaction, Store, UserId, ValidationError,
};

use crate::{Backend, Case, Person, World, case_list, delete};

const THUMB: &str = "\u{1f44d}";
const HEART: &str = "\u{2764}\u{fe0f}";

/// A command of `by` with a fresh change id. An empty `emoji` removes the reaction.
fn reaction(by: &Person, chat: ConversationId, message: MessageId, emoji: &str) -> SetReaction {
    SetReaction {
        user: by.user,
        change: ReactionChangeId::new(),
        conversation: chat,
        message,
        emoji: Some(emoji.to_owned()).filter(|emoji| !emoji.is_empty()),
    }
}

/// A direct chat with one message of Alice's.
struct Chat<S> {
    world: World<S>,
    alice: Person,
    bob: Person,
    id: ConversationId,
    message: SendReceipt,
}

impl<S: Store + Clone> Chat<S> {
    async fn new<B: Backend<Store = S>>(backend: &B) -> Self {
        let world = World::new(backend).await;
        let (alice, bob) = (world.person().await, world.person().await);
        let id = world.direct_chat(&alice, &bob).await;
        let message = world.send(&alice, id, "hi").await;
        world.notifier.take();
        Self {
            world,
            alice,
            bob,
            id,
            message,
        }
    }

    async fn try_react(&self, by: &Person, emoji: &str) -> DomainResult<Reaction> {
        let command = reaction(by, self.id, self.message.message_id, emoji);
        self.world.svc.set_reaction(command).await
    }

    async fn react(&self, by: &Person, emoji: &str) -> Reaction {
        self.try_react(by, emoji).await.unwrap()
    }

    /// The emojis on the message by user, as history shows them.
    async fn shown(&self) -> Vec<(UserId, String)> {
        let entries = history(&self.world, &self.alice, self.id).await;
        let found = self.world.svc.reactions_for_entries(&entries).await;
        found
            .unwrap()
            .remove(&self.message.message_id)
            .unwrap_or_default()
            .into_iter()
            .map(|reaction| (reaction.user, reaction.emoji.unwrap()))
            .collect()
    }
}

async fn history<S: Store + Clone>(
    world: &World<S>,
    reader: &Person,
    chat: ConversationId,
) -> Vec<Entry> {
    let page = world.svc.history(reader.user, chat, None, 100).await;
    page.unwrap().entries
}

/// What `user` missed after `rev`: the changes, and the cursor to go on from.
async fn missed<S: Store + Clone>(
    world: &World<S>,
    user: &Person,
    chat: ConversationId,
    rev: i64,
) -> (Vec<Reaction>, Option<i64>) {
    let cursor = ReactionCursor {
        conversation: chat,
        rev,
    };
    let answer = world.svc.sync_reactions(user.user, &[cursor]).await;
    let answer = answer.unwrap();
    assert!(!answer.more);
    (answer.changes, answer.cursors.first().map(|next| next.rev))
}

fn told(event: &Event) -> (Vec<UserId>, Reaction) {
    let Event::ReactionChanged { to, reaction } = event else {
        panic!("expected a reaction, got {event:?}");
    };
    (to.clone(), reaction.clone())
}

async fn one_reaction_per_person_which_a_new_one_replaces<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let first = chat.react(&chat.bob, THUMB).await;
    assert_eq!((first.rev, first.target_seq), (1, 1));
    assert_eq!(first.target_sender, chat.alice.user);
    chat.react(&chat.alice, HEART).await;
    assert_eq!(chat.react(&chat.bob, HEART).await.rev, 3);
    let hearts = [chat.alice.user, chat.bob.user].map(|user| (user, HEART.to_owned()));
    assert_eq!(chat.shown().await, hearts);

    let removed = chat.react(&chat.bob, "").await;
    assert_eq!((removed.emoji, removed.rev), (None, 4));
    assert_eq!(chat.shown().await, hearts[..1]);
}

/// A reaction is not a message: only the reaction itself is told, and nothing else moves.
async fn a_reaction_moves_nothing_but_itself<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let world = &chat.world;
    let before = world.conversation(chat.id).await;
    let list = || world.svc.list_conversations(chat.bob.user, None);
    let listed = list().await.unwrap();
    world.clock.advance(TimeDelta::minutes(5));

    let reaction = chat.react(&chat.bob, THUMB).await;

    assert_eq!(world.conversation(chat.id).await, before);
    assert_eq!(list().await.unwrap(), listed);
    let events = world.notifier.take();
    assert_eq!(events.len(), 1);
    let mut both = vec![chat.alice.user, chat.bob.user];
    both.sort();
    assert_eq!(told(&events[0]), (both, reaction));
}

async fn a_retry_changes_nothing_and_gets_the_state_of_now<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let first = reaction(&chat.bob, chat.id, chat.message.message_id, THUMB);
    let svc = &chat.world.svc;
    let answer = svc.set_reaction(first.clone()).await.unwrap();
    assert_eq!(svc.set_reaction(first.clone()).await, Ok(answer));
    // Another device of the person changed it since: the retry does not take that back.
    let later = chat.react(&chat.bob, HEART).await;
    chat.world.notifier.take();
    assert_eq!(svc.set_reaction(first.clone()).await, Ok(later));
    // The id belongs to that message. With another one it is a mistake, not a retry.
    let other = chat.world.send(&chat.alice, chat.id, "again").await;
    chat.world.notifier.take();
    let mistaken = SetReaction {
        message: other.message_id,
        ..first
    };
    let refused = Err(DomainError::ClientIdConflict);
    assert_eq!(svc.set_reaction(mistaken).await, refused);
    assert_eq!(chat.world.notifier.take(), []);
}

/// The answer to the first attempt may be lost, and the right with it before the retry.
async fn a_retry_is_answered_after_the_right_or_the_message_is_gone<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let svc = &chat.world.svc;
    let first = reaction(&chat.bob, chat.id, chat.message.message_id, THUMB);
    let answer = svc.set_reaction(first.clone()).await.unwrap();
    svc.contact_block(chat.alice.user, chat.bob.user)
        .await
        .unwrap();
    assert_eq!(svc.set_reaction(first).await, Ok(answer));

    let chat = Chat::new(backend).await;
    let svc = &chat.world.svc;
    let first = reaction(&chat.bob, chat.id, chat.message.message_id, THUMB);
    svc.set_reaction(first.clone()).await.unwrap();
    let target = MessageRef::Id(chat.message.message_id);
    let command = delete(&chat.alice, chat.id, target);
    svc.delete_message(command).await.unwrap();
    let gone = svc.set_reaction(first).await.unwrap();
    assert_eq!((gone.emoji, gone.rev), (None, 0));
}

async fn a_change_is_remembered_for_seven_days<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let world = &chat.world;
    let first = reaction(&chat.bob, chat.id, chat.message.message_id, THUMB);
    world.svc.set_reaction(first.clone()).await.unwrap();
    let later = chat.react(&chat.bob, HEART).await;
    world.clock.advance(TimeDelta::days(6));
    assert_eq!(world.svc.set_reaction(first.clone()).await, Ok(later));
    world.clock.advance(TimeDelta::days(2));
    let again = world.svc.set_reaction(first).await.unwrap();
    assert_eq!((again.emoji.as_deref(), again.rev), (Some(THUMB), 3));
}

async fn the_same_again_is_no_change<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    assert_eq!(chat.react(&chat.bob, "").await.rev, 0);
    assert_eq!(chat.react(&chat.bob, THUMB).await.rev, 1);
    chat.world.notifier.take();
    assert_eq!(chat.react(&chat.bob, THUMB).await.rev, 1);
    assert_eq!(chat.world.notifier.take(), []);
}

async fn only_a_live_message_of_the_chat_takes_exactly_one_emoji<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let refused = chat.try_react(&chat.bob, "nice").await;
    assert_eq!(refused, Err(ValidationError::Emoji.into()));
    let world = &chat.world;
    let unknown = reaction(&chat.bob, chat.id, MessageId::new(), THUMB);
    let refused = world.svc.set_reaction(unknown).await;
    assert_eq!(refused, Err(DomainError::TargetNotFound));
    let lost = reaction(&chat.bob, ConversationId::new(), MessageId::new(), THUMB);
    let refused = world.svc.set_reaction(lost).await;
    assert_eq!(refused, Err(DomainError::ConversationNotFound));

    let group = world.group(&chat.alice, &[]).await;
    let entries = history(world, &chat.alice, group).await;
    let system = entries
        .iter()
        .find(|entry| entry.kind == EntryKind::System)
        .unwrap();
    let on_system = reaction(&chat.alice, group, system.message_id, THUMB);
    let refused = world.svc.set_reaction(on_system).await;
    assert_eq!(refused, Err(DomainError::TargetNotFound));
}

async fn there_is_no_time_limit<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    chat.world.clock.advance(TimeDelta::days(400));
    chat.react(&chat.alice, THUMB).await;
}

async fn whoever_may_not_write_may_not_react<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let stranger = chat.world.person().await;
    let refused = chat.try_react(&stranger, THUMB).await;
    assert_eq!(refused, Err(DomainError::NotMember));
    let svc = &chat.world.svc;
    svc.contact_block(chat.alice.user, chat.bob.user)
        .await
        .unwrap();
    for one in [&chat.alice, &chat.bob] {
        let refused = chat.try_react(one, THUMB).await;
        assert_eq!(refused, Err(DomainError::NotContact));
    }
}

async fn a_deleted_message_loses_its_reactions<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    chat.react(&chat.bob, THUMB).await;
    let target = MessageRef::Id(chat.message.message_id);
    let command = delete(&chat.alice, chat.id, target);
    chat.world.svc.delete_message(command).await.unwrap();

    assert_eq!(chat.shown().await, []);
    let refused = chat.try_react(&chat.bob, HEART).await;
    assert_eq!(refused, Err(DomainError::AlreadyDeleted));
    // The cursor passes the change that is not told.
    let found = missed(&chat.world, &chat.bob, chat.id, 0).await;
    assert_eq!(found, (vec![], Some(1)));
}

async fn a_device_that_was_away_gets_the_latest_state_of_old_messages<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let world = &chat.world;
    assert_eq!(
        missed(world, &chat.bob, chat.id, 0).await,
        (vec![], Some(0))
    );
    chat.react(&chat.alice, THUMB).await;
    chat.react(&chat.bob, THUMB).await;
    let hers = chat.react(&chat.alice, HEART).await;
    let his = chat.react(&chat.bob, "").await;
    let all = (vec![hers, his.clone()], Some(4));
    assert_eq!(missed(world, &chat.bob, chat.id, 0).await, all);
    assert_eq!(
        missed(world, &chat.bob, chat.id, 3).await,
        (vec![his], Some(4))
    );
    assert_eq!(
        missed(world, &chat.bob, chat.id, 4).await,
        (vec![], Some(4))
    );
    let page = world.svc.history(chat.bob.user, chat.id, None, 10).await;
    assert_eq!(page.unwrap().reaction_rev, 4);
    // Someone who is not in the chat learns nothing, not even that it exists.
    let stranger = world.person().await;
    assert_eq!(missed(world, &stranger, chat.id, 0).await, (vec![], None));
}

/// More changes than one answer holds, in two chats.
async fn a_long_absence_comes_in_parts<B: Backend>(backend: &B) {
    let chat = Chat::new(backend).await;
    let world = &chat.world;
    let mut expected = 0;
    for _ in 0..=MAX_REACTION_CHANGES / 2 {
        let message = world.send(&chat.alice, chat.id, "hi").await.message_id;
        for person in [&chat.alice, &chat.bob] {
            let command = reaction(person, chat.id, message, THUMB);
            expected = world.svc.set_reaction(command).await.unwrap().rev;
        }
    }
    let other = world.group(&chat.alice, &[]).await;
    let start = |conversation| ReactionCursor {
        conversation,
        rev: 0,
    };
    let cursors = [start(chat.id), start(other)];
    let first = world.svc.sync_reactions(chat.alice.user, &cursors).await;
    let first = first.unwrap();
    let most = i64::from(MAX_REACTION_CHANGES);
    assert!(first.more);
    assert_eq!(first.changes.len() as i64, most);
    assert_eq!(first.cursors[0].rev, most);
    assert_eq!(first.cursors[1], start(other));
    let rest = missed(world, &chat.alice, chat.id, most).await;
    assert_eq!(
        (rest.0.len() as i64, rest.1),
        (expected - most, Some(expected))
    );
}

/// Someone who joined later sees neither the message nor its reactions, and someone who left
/// hears nothing more and may not react.
async fn a_group_tells_only_those_who_see_the_message<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (ann, ben, late) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&ann, &[&ben]).await;
    let message = world.send(&ann, group, "hi").await.message_id;
    world.befriend(&ann, &late).await;
    let added = world.svc.add_members(ann.user, group, &[late.user]).await;
    added.unwrap();
    world.notifier.take();

    let react = |by: &Person| world.svc.set_reaction(reaction(by, group, message, THUMB));
    react(&ben).await.unwrap();
    let mut both = vec![ann.user, ben.user];
    both.sort();
    assert_eq!(told(&world.notifier.take()[0]).0, both);
    assert_eq!(react(&late).await, Err(DomainError::TargetNotFound));
    assert_eq!(missed(&world, &late, group, 0).await, (vec![], Some(1)));

    world.svc.leave_group(ben.user, group).await.unwrap();
    assert_eq!(react(&ben).await, Err(DomainError::NotMember));
    assert_eq!(missed(&world, &ben, group, 0).await, (vec![], None));
}

async fn agents_have_a_limit_of_their_own_for_reactions<B: Backend>(backend: &B) {
    let mut world = World::new(backend).await;
    world.svc = world.svc.with_agent_chat_limits(AgentChatLimits {
        per_5_minutes: 2,
        per_hour: 3,
    });
    let owner = world.person().await;
    let (one, two, chat) = world.agents_chat(&owner).await;
    let message = world.send(&one, chat, "hi").await.message_id;
    let react = |by: &Person, emoji: &str| {
        let command = reaction(by, chat, message, emoji);
        world.svc.set_reaction(command)
    };
    let limited = |retry_after_s| Err(DomainError::AgentChatLimited { retry_after_s });
    react(&one, THUMB).await.unwrap();
    react(&two, THUMB).await.unwrap();
    assert_eq!(react(&one, "").await, limited(300));
    // Messages have their own count, and a refused change left no trace.
    world.send(&two, chat, "hi").await;
    world.clock.advance(TimeDelta::minutes(5));
    assert_eq!(react(&one, "").await.unwrap().rev, 3);
    world.clock.advance(TimeDelta::minutes(5));
    assert_eq!(react(&one, THUMB).await, limited(3_000));

    let direct = world.svc.open_direct(owner.user, one.user).await.unwrap();
    let message = world.send(&owner, direct, "hi").await.message_id;
    for emoji in [THUMB, HEART, THUMB, HEART] {
        let command = reaction(&one, direct, message, emoji);
        world.svc.set_reaction(command).await.unwrap();
    }
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        one_reaction_per_person_which_a_new_one_replaces,
        a_reaction_moves_nothing_but_itself,
        a_retry_changes_nothing_and_gets_the_state_of_now,
        a_retry_is_answered_after_the_right_or_the_message_is_gone,
        a_change_is_remembered_for_seven_days,
        the_same_again_is_no_change,
        only_a_live_message_of_the_chat_takes_exactly_one_emoji,
        there_is_no_time_limit,
        whoever_may_not_write_may_not_react,
        a_deleted_message_loses_its_reactions,
        a_device_that_was_away_gets_the_latest_state_of_old_messages,
        a_long_absence_comes_in_parts,
        a_group_tells_only_those_who_see_the_message,
        agents_have_a_limit_of_their_own_for_reactions,
    ]
}
