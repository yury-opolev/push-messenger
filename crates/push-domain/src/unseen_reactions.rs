//! Which reactions a person has not seen yet (docs/reactions.md). A mark per person and chat
//! says up to which rev they saw. No mark means nothing seen: a new member has no visible
//! message of their own that anybody could have reacted to before.

use std::collections::HashMap;

use crate::clock::Clock;
use crate::conversations::require_member;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::notify::{Event, Notifier};
use crate::reactions::{ReactionTx, Unseen};
use crate::service::Messaging;
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// For each of these conversations that has one: the current reactions by somebody else to
    /// messages of the user's that the user has not seen, as the latest one and their number.
    pub async fn unseen_reactions(
        &self,
        user: UserId,
        conversations: &[ConversationId],
    ) -> DomainResult<HashMap<ConversationId, Unseen>> {
        if conversations.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tx = self.store.begin().await?;
        let found = tx.unseen_reactions(user, conversations).await?;
        tx.rollback().await?;
        Ok(found
            .into_iter()
            .map(|unseen| (unseen.latest.conversation, unseen))
            .collect())
    }

    /// The user saw the reactions of the conversation up to `rev`. It moves only forward, and
    /// not past the latest change, so that no later reaction counts as seen.
    pub async fn see_reactions(
        &self,
        user: UserId,
        conversation: ConversationId,
        rev: i64,
    ) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        if !require_member(&mut tx, conversation, user)
            .await?
            .is_current()
        {
            return Err(DomainError::NotMember);
        }
        let last = tx.last_reaction_revs(&[conversation]).await?;
        let rev = rev.min(last.get(&conversation).copied().unwrap_or(0));
        let moved = rev > 0 && tx.mark_reactions_seen(user, conversation, rev).await?;
        tx.commit().await?;
        if moved {
            let seen = Event::ReactionsSeen {
                user,
                conversation,
                rev,
            };
            self.publish(vec![seen]).await;
        }
        Ok(())
    }
}
