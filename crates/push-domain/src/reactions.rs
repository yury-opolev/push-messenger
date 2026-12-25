//! Emoji reactions (docs/reactions.md): one emoji per person and message, apart from the log.
//! A reaction takes no `seq`, so it is never unread, never moves a position and never changes
//! the order of the chats.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::clock::Clock;
use crate::conversations::require_conversation;
use crate::edit::{MessageRef, resolve_target};
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, MessageId, ReactionChangeId, UserId};
use crate::model::{Conversation, Entry, EntryKind, Member};
use crate::notify::{Event, Notifier};
use crate::send::require_contacts;
use crate::service::{Messaging, current_member_ids};
use crate::store::{Store, Tx};
use crate::validation::ValidationError;

/// The longest emoji, in bytes.
pub const MAX_EMOJI_BYTES: usize = 64;
/// The most conversations one [`Messaging::sync_reactions`] names.
pub const MAX_REACTION_CURSORS: usize = 500;
/// The most changes one [`Messaging::sync_reactions`] returns.
pub const MAX_REACTION_CHANGES: u32 = 500;
/// How long a change is remembered: a retry within this time changes nothing.
pub const REACTION_CHANGE_KEPT: TimeDelta = TimeDelta::days(7);

/// Sets or, without an emoji, removes the reaction of `user` to a message. `user` comes from
/// the verified token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetReaction {
    pub user: UserId,
    /// Chosen by the client before the first attempt and reused on every retry.
    pub change: ReactionChangeId,
    pub conversation: ConversationId,
    pub message: MessageId,
    pub emoji: Option<String>,
}

/// One person's reaction to one message, as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub conversation: ConversationId,
    pub message: MessageId,
    /// The seq of the message.
    pub target_seq: i64,
    /// Who wrote the message.
    pub target_sender: UserId,
    pub user: UserId,
    /// `None`: removed, or never set.
    pub emoji: Option<String>,
    /// The number of the change in its conversation; 0 when there never was one.
    pub rev: i64,
}

/// How far a device knows the reaction changes of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReactionCursor {
    pub conversation: ConversationId,
    pub rev: i64,
}

/// The reaction changes a device missed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReactionChanges {
    pub changes: Vec<Reaction>,
    /// Where to go on, for each conversation the user may still read.
    pub cursors: Vec<ReactionCursor>,
    pub more: bool,
}

/// The most unseen reactions that are counted for one conversation.
pub const MAX_UNSEEN_REACTIONS: u32 = 100;

/// What a person has not seen of the reactions in one conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unseen {
    pub latest: Reaction,
    /// One for each person and message, 1 to [`MAX_UNSEEN_REACTIONS`].
    pub count: u32,
}

/// What reactions need of a [`Tx`]. A reaction to a deleted message is never returned.
#[async_trait]
pub trait ReactionTx: Send {
    /// Locks the conversation as [`Tx::next_seq`] does, and changes nothing. No stronger: a
    /// new device of a member must not wait for it. Fails with `ConversationNotFound` when
    /// there is none.
    async fn lock_conversation(&mut self, conversation: ConversationId) -> DomainResult<()>;
    /// Remembers a change made at `at`, and forgets those of the conversation from before
    /// `forget`. Returns whether it is new. Fails with `ClientIdConflict` when the user made
    /// it to another message. The caller holds the conversation lock.
    async fn log_reaction_change(
        &mut self,
        conversation: ConversationId,
        by: (UserId, ReactionChangeId, MessageId),
        at: DateTime<Utc>,
        forget: DateTime<Utc>,
    ) -> DomainResult<bool>;
    /// When the changes of the conversation were made, newest first, at most `limit`.
    async fn reaction_change_times(
        &mut self,
        conversation: ConversationId,
        limit: u32,
    ) -> DomainResult<Vec<DateTime<Utc>>>;
    /// Takes the next rev of the conversation; the first is 1.
    async fn next_reaction_rev(&mut self, conversation: ConversationId) -> DomainResult<i64>;
    /// The last rev of each conversation that has one.
    async fn last_reaction_revs(
        &mut self,
        conversations: &[ConversationId],
    ) -> DomainResult<HashMap<ConversationId, i64>>;
    /// Inserts or replaces the reaction of `user` to the message at `target_seq`.
    async fn put_reaction(&mut self, reaction: &Reaction) -> DomainResult<()>;
    /// The stored state of `user`'s reaction to the message at `seq`, a removed one included.
    async fn reaction_of(
        &mut self,
        conversation: ConversationId,
        seq: i64,
        user: UserId,
    ) -> DomainResult<Option<Reaction>>;
    /// The current reactions to these messages by rev, without the removed ones.
    async fn reactions_to(&mut self, messages: &[MessageId]) -> DomainResult<Vec<Reaction>>;
    /// The reactions changed after `cursor` by rev, removed ones included, at most `limit`.
    /// Those to messages before `visible_from` are left out.
    async fn reactions_after(
        &mut self,
        cursor: ReactionCursor,
        visible_from: i64,
        limit: u32,
    ) -> DomainResult<Vec<Reaction>>;
    /// The unseen reactions of each of these conversations that `user` is a current member of
    /// and that has one: set by somebody else, on a message of `user`'s that they may see.
    async fn unseen_reactions(
        &mut self,
        user: UserId,
        conversations: &[ConversationId],
    ) -> DomainResult<Vec<Unseen>>;
    /// Moves the user's mark forward to `rev`. Returns whether it moved.
    async fn mark_reactions_seen(
        &mut self,
        user: UserId,
        conversation: ConversationId,
        rev: i64,
    ) -> DomainResult<bool>;
    /// Deletes every reaction to the message at `seq`.
    async fn delete_reactions(
        &mut self,
        conversation: ConversationId,
        seq: i64,
    ) -> DomainResult<()>;
}

/// The emoji in its full form, if `text` is exactly one emoji of the Unicode list. Checking
/// against the list leaves no room for text: a sequence that Unicode does not name is refused.
pub fn validate_emoji(text: &str) -> Result<String, ValidationError> {
    if text.len() > MAX_EMOJI_BYTES {
        return Err(ValidationError::Emoji);
    }
    emojis::get(text)
        .map(|emoji| emoji.as_str().to_owned())
        .ok_or(ValidationError::Emoji)
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Sets, replaces or removes the user's reaction, and tells every member who may see the
    /// message. It asks for the same rights as a send. A retry changes nothing and gets the
    /// reaction as it is now. So does a change to what is already there.
    pub async fn set_reaction(&self, command: SetReaction) -> DomainResult<Reaction> {
        let emoji = command.emoji.as_deref().map(validate_emoji).transpose()?;
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        tx.lock_conversation(command.conversation).await?;
        let conversation = require_conversation(&mut tx, command.conversation).await?;
        tx.lock_users(&[command.user]).await?;
        let members = tx.members(conversation.id).await?;
        let member = members
            .iter()
            .find(|member| member.user_id == command.user)
            .cloned()
            .ok_or(DomainError::NotMember)?;
        let by = (command.user, command.change, command.message);
        let forget = now - REACTION_CHANGE_KEPT;
        let is_new = tx
            .log_reaction_change(conversation.id, by, now, forget)
            .await?;
        // As for a send, a retry is answered even when the user has since lost the right to
        // react, or the message is deleted by now.
        if is_new {
            require_right(&mut tx, &conversation, &members, &member).await?;
        }
        let target = resolve_target(&mut tx, &member, MessageRef::Id(command.message)).await?;
        let current = current_reaction(&mut tx, &target, command.user).await?;
        if !is_new {
            tx.rollback().await?;
            return Ok(current);
        }
        if target.deleted_at.is_some() {
            return Err(DomainError::AlreadyDeleted);
        }
        self.agent_chat_limits
            .check_reactions(&mut tx, &members, &member, now)
            .await?;
        if current.emoji == emoji {
            tx.commit().await?;
            return Ok(current);
        }
        let changed = Reaction {
            emoji,
            rev: tx.next_reaction_rev(command.conversation).await?,
            ..current
        };
        tx.put_reaction(&changed).await?;
        tx.commit().await?;
        self.publish(vec![told(&members, &changed)]).await;
        Ok(changed)
    }

    /// The changes after each cursor. A conversation that the user is not a current member of
    /// is left out. A returned cursor also passes the changes that the user is not given.
    pub async fn sync_reactions(
        &self,
        user: UserId,
        cursors: &[ReactionCursor],
    ) -> DomainResult<ReactionChanges> {
        if cursors.len() > MAX_REACTION_CURSORS {
            return Err(ValidationError::ReactionCursors.into());
        }
        let mut tx = self.store.begin().await?;
        let visible: HashMap<ConversationId, i64> = tx
            .memberships(user)
            .await?
            .into_iter()
            .filter(|(_, member)| member.is_current())
            .map(|(conversation, member)| (conversation.id, member.visible_from_seq))
            .collect();
        let asked: Vec<ConversationId> = cursors.iter().map(|cursor| cursor.conversation).collect();
        // Read before the changes: one that commits in between is returned again, never lost.
        let last = tx.last_reaction_revs(&asked).await?;
        let mut answer = ReactionChanges::default();
        for cursor in cursors {
            let Some(visible_from) = visible.get(&cursor.conversation) else {
                continue;
            };
            let end = last.get(&cursor.conversation).copied().unwrap_or(0);
            catch_up(&mut tx, *cursor, (*visible_from, end), &mut answer).await?;
        }
        tx.rollback().await?;
        Ok(answer)
    }

    /// The current reactions to the live messages among `entries`, by message.
    pub async fn reactions_for_entries(
        &self,
        entries: &[Entry],
    ) -> DomainResult<HashMap<MessageId, Vec<Reaction>>> {
        let messages: Vec<MessageId> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Message && entry.deleted_at.is_none())
            .map(|entry| entry.message_id)
            .collect();
        let mut by_message: HashMap<MessageId, Vec<Reaction>> = HashMap::new();
        if messages.is_empty() {
            return Ok(by_message);
        }
        let mut tx = self.store.begin().await?;
        let found = tx.reactions_to(&messages).await?;
        tx.rollback().await?;
        for reaction in found {
            by_message
                .entry(reaction.message)
                .or_default()
                .push(reaction);
        }
        Ok(by_message)
    }
}

/// Fails unless `member` may write in the conversation now. The caller holds the conversation
/// lock and the user's.
async fn require_right<T: Tx>(
    tx: &mut T,
    conversation: &Conversation,
    members: &[Member],
    member: &Member,
) -> DomainResult<()> {
    if tx.is_user_deleted(member.user_id).await? {
        return Err(DomainError::NotAllowed);
    }
    if !member.is_current() {
        return Err(DomainError::NotMember);
    }
    require_contacts(tx, conversation, members, member.user_id).await
}

/// Adds the changes after `cursor` to `answer`, as far as it has room. `end` is the last rev of
/// the conversation.
async fn catch_up<T: Tx>(
    tx: &mut T,
    cursor: ReactionCursor,
    (visible_from, end): (i64, i64),
    answer: &mut ReactionChanges,
) -> DomainResult<()> {
    let mut next = ReactionCursor { rev: end, ..cursor };
    if cursor.rev < end {
        let room = MAX_REACTION_CHANGES as usize - answer.changes.len();
        let limit = u32::try_from(room).unwrap_or(MAX_REACTION_CHANGES);
        // One beyond the room tells whether more are waiting.
        let mut found = tx.reactions_after(cursor, visible_from, limit + 1).await?;
        if found.len() > room {
            found.truncate(room);
            next.rev = found.last().map_or(cursor.rev, |last| last.rev);
            answer.more = true;
        }
        answer.changes.extend(found);
    }
    answer.cursors.push(next);
    Ok(())
}

/// The user's reaction to `target` as stored, or as one that was never set.
async fn current_reaction<T: Tx>(
    tx: &mut T,
    target: &Entry,
    user: UserId,
) -> DomainResult<Reaction> {
    let stored = tx
        .reaction_of(target.conversation_id, target.seq, user)
        .await?;
    Ok(stored.unwrap_or(Reaction {
        conversation: target.conversation_id,
        message: target.message_id,
        target_seq: target.seq,
        target_sender: target.sender_id,
        user,
        emoji: None,
        rev: 0,
    }))
}

/// Tells the current members who may see the message.
fn told(members: &[Member], reaction: &Reaction) -> Event {
    let mut seeing = members.to_vec();
    seeing.retain(|member| member.visible_from_seq <= reaction.target_seq);
    Event::ReactionChanged {
        to: current_member_ids(&seeing),
        reaction: reaction.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_emoji_of_any_kind_is_taken() {
        for emoji in [
            "\u{1f44d}",
            "\u{1f44d}\u{1f3fd}",
            "\u{2764}\u{fe0f}",
            "\u{1f1e9}\u{1f1f0}",
            "1\u{fe0f}\u{20e3}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
            "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
        ] {
            assert_eq!(validate_emoji(emoji), Ok(emoji.to_owned()), "{emoji}");
        }
    }

    #[test]
    fn an_emoji_without_its_variation_selector_takes_its_full_form() {
        let full = "\u{2764}\u{fe0f}".to_owned();
        assert_eq!(validate_emoji("\u{2764}"), Ok(full));
    }

    #[test]
    fn anything_else_is_refused() {
        let long = "\u{1f44d}".repeat(17);
        for text in [
            "",
            "a",
            "1",
            "ok",
            " \u{1f44d}",
            "\u{1f44d}\u{1f44d}",
            "\u{1f44d}a",
            "\u{200d}",
            "\u{1f3f4}\u{e0061}\u{e0062}\u{e007f}",
            &long,
        ] {
            assert_eq!(
                validate_emoji(text),
                Err(ValidationError::Emoji),
                "{text:?}"
            );
        }
    }
}
