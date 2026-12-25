//! The reactions of the in-memory store.

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{InMemoryTx, State};
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, MessageId, ReactionChangeId, UserId};
use crate::reactions::{MAX_UNSEEN_REACTIONS, Reaction, ReactionCursor, ReactionTx, Unseen};

#[derive(Debug, Clone, Default)]
pub(super) struct ReactionState {
    rows: BTreeMap<(ConversationId, i64, UserId), Reaction>,
    revs: HashMap<ConversationId, i64>,
    changes: BTreeMap<(ConversationId, UserId, ReactionChangeId), (MessageId, DateTime<Utc>)>,
    seen: HashMap<(UserId, ConversationId), i64>,
}

impl State {
    /// The stored reactions that `wanted` picks, by rev, without those to deleted messages.
    fn live_reactions(&self, wanted: impl Fn(&Reaction) -> bool) -> Vec<Reaction> {
        let live = |row: &&Reaction| {
            self.entries
                .get(&(row.conversation, row.target_seq))
                .is_some_and(|entry| entry.deleted_at.is_none())
        };
        let rows = self.reactions.rows.values();
        let mut found: Vec<Reaction> = rows
            .filter(|row| wanted(row))
            .filter(live)
            .cloned()
            .collect();
        found.sort_by_key(|row| (row.conversation, row.rev));
        found
    }
}

#[async_trait]
impl ReactionTx for InMemoryTx {
    async fn lock_conversation(&mut self, conversation: ConversationId) -> DomainResult<()> {
        match self.work.conversations.contains_key(&conversation) {
            true => Ok(()),
            false => Err(DomainError::ConversationNotFound),
        }
    }

    async fn log_reaction_change(
        &mut self,
        conversation: ConversationId,
        (user, change, message): (UserId, ReactionChangeId, MessageId),
        at: DateTime<Utc>,
        forget: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let changes = &mut self.work.reactions.changes;
        changes.retain(|(chat, ..), (_, made)| *chat != conversation || *made >= forget);
        let key = (conversation, user, change);
        match changes.get(&key) {
            Some((made_to, _)) if *made_to != message => Err(DomainError::ClientIdConflict),
            Some(_) => Ok(false),
            None => {
                changes.insert(key, (message, at));
                Ok(true)
            }
        }
    }

    async fn reaction_change_times(
        &mut self,
        conversation: ConversationId,
        limit: u32,
    ) -> DomainResult<Vec<DateTime<Utc>>> {
        let changes = self.work.reactions.changes.iter();
        let mut times: Vec<_> = changes
            .filter(|((chat, ..), _)| *chat == conversation)
            .map(|(_, (_, at))| *at)
            .collect();
        times.sort_by_key(|at| std::cmp::Reverse(*at));
        times.truncate(limit as usize);
        Ok(times)
    }

    async fn next_reaction_rev(&mut self, conversation: ConversationId) -> DomainResult<i64> {
        let rev = self.work.reactions.revs.entry(conversation).or_insert(0);
        *rev += 1;
        Ok(*rev)
    }

    async fn last_reaction_revs(
        &mut self,
        conversations: &[ConversationId],
    ) -> DomainResult<HashMap<ConversationId, i64>> {
        let revs = &self.work.reactions.revs;
        Ok(conversations
            .iter()
            .filter_map(|id| Some((*id, *revs.get(id)?)))
            .collect())
    }

    async fn put_reaction(&mut self, reaction: &Reaction) -> DomainResult<()> {
        let key = (reaction.conversation, reaction.target_seq, reaction.user);
        self.work.reactions.rows.insert(key, reaction.clone());
        Ok(())
    }

    async fn reaction_of(
        &mut self,
        conversation: ConversationId,
        seq: i64,
        user: UserId,
    ) -> DomainResult<Option<Reaction>> {
        let key = (conversation, seq, user);
        let found = self
            .work
            .live_reactions(|row| (row.conversation, row.target_seq, row.user) == key);
        Ok(found.into_iter().next())
    }

    async fn reactions_to(&mut self, messages: &[MessageId]) -> DomainResult<Vec<Reaction>> {
        Ok(self
            .work
            .live_reactions(|row| row.emoji.is_some() && messages.contains(&row.message)))
    }

    async fn reactions_after(
        &mut self,
        cursor: ReactionCursor,
        visible_from: i64,
        limit: u32,
    ) -> DomainResult<Vec<Reaction>> {
        let mut found = self.work.live_reactions(|row| {
            row.conversation == cursor.conversation
                && row.rev > cursor.rev
                && row.target_seq >= visible_from
        });
        found.truncate(limit as usize);
        Ok(found)
    }

    async fn unseen_reactions(
        &mut self,
        user: UserId,
        conversations: &[ConversationId],
    ) -> DomainResult<Vec<Unseen>> {
        let work = &self.work;
        let mut found = Vec::new();
        for chat in conversations {
            let Some(member) = work.members.get(&(*chat, user)).filter(|m| m.is_current()) else {
                continue;
            };
            let seen = work.reactions.seen.get(&(user, *chat)).copied();
            let mut unseen = work.live_reactions(|row| {
                row.conversation == *chat
                    && row.rev > seen.unwrap_or(0)
                    && row.target_seq >= member.visible_from_seq
                    && row.target_sender == user
                    && row.user != user
                    && row.emoji.is_some()
            });
            let count = u32::try_from(unseen.len()).unwrap_or(u32::MAX);
            found.extend(unseen.pop().map(|latest| Unseen {
                latest,
                count: count.min(MAX_UNSEEN_REACTIONS),
            }));
        }
        Ok(found)
    }

    async fn mark_reactions_seen(
        &mut self,
        user: UserId,
        conversation: ConversationId,
        rev: i64,
    ) -> DomainResult<bool> {
        let marks = &mut self.work.reactions.seen;
        let mark = marks.entry((user, conversation)).or_insert(0);
        let moved = rev > *mark;
        *mark = rev.max(*mark);
        Ok(moved)
    }

    async fn delete_reactions(
        &mut self,
        conversation: ConversationId,
        seq: i64,
    ) -> DomainResult<()> {
        let rows = &mut self.work.reactions.rows;
        rows.retain(|(chat, target, _), _| (*chat, *target) != (conversation, seq));
        Ok(())
    }
}
