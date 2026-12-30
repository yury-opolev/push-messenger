//! Per-user direct hiding and deleted agents (published contract: docs/deleted-accounts.md).

use crate::audit::{self, Moment, ViewChange};
use crate::clock::Clock;
use crate::conversations::{require_conversation, require_member};
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::{ContactState, ConversationKind};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::stops::StopTx;
use crate::store::{Store, Tx};
use crate::validation::ValidationError;

/// Hides the direct conversation of a member, or shows it, on `tx`. Returns the events to
/// publish once it commits; none when nothing changed.
pub(crate) async fn set_hidden_on<T: Tx>(
    tx: &mut T,
    (user, conversation): (UserId, ConversationId),
    hidden: bool,
    at: Moment<'_>,
) -> DomainResult<Vec<Event>> {
    audit::lock_conversation(tx, at, conversation).await?;
    let changed = tx
        .set_conversation_hidden(conversation, user, hidden, at.now)
        .await?;
    if !changed {
        return Ok(Vec::new());
    }
    let peer_deleted = peer_deleted(tx, user, conversation).await?;
    let change = ViewChange::by(user, conversation, hidden);
    let told = audit::hidden(tx, at, change).await?;
    let mut events = vec![Event::ConversationFlags {
        user,
        conversation,
        hidden,
        peer_deleted,
    }];
    events.extend(told);
    Ok(events)
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Hides a direct conversation from `user`'s own listings, on all of their devices;
    /// the other member's view is unchanged. A new message in it shows it again.
    /// Idempotent: hiding a hidden conversation changes and publishes nothing. A group is
    /// `Invalid(NotDirect)`.
    pub async fn hide_conversation(
        &self,
        user: UserId,
        conversation: ConversationId,
    ) -> DomainResult<()> {
        self.set_hidden(user, conversation, true).await
    }

    /// Shows a hidden direct conversation again; as [`Self::hide_conversation`].
    pub async fn unhide_conversation(
        &self,
        user: UserId,
        conversation: ConversationId,
    ) -> DomainResult<()> {
        self.set_hidden(user, conversation, false).await
    }

    async fn set_hidden(
        &self,
        user: UserId,
        conversation: ConversationId,
        hidden: bool,
    ) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        let found = require_conversation(&mut tx, conversation).await?;
        require_member(&mut tx, conversation, user).await?;
        if found.kind != ConversationKind::Direct {
            return Err(ValidationError::NotDirect.into());
        }
        let events = set_hidden_on(&mut tx, (user, conversation), hidden, self.moment()).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// Records auth's deletion, preserving its first time and all message history.
    /// Agents hide direct chats once and leave groups with normal membership entries.
    /// Human deletion keeps each peer's hide choice. Replay repairs legacy tombstones
    /// and incomplete cleanup, without undoing later direct unhide.
    pub async fn user_deleted(&self, user: UserId) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        tx.lock_users(&[user]).await?;
        tx.insert_user(user).await?;
        let agent = tx.agent_owner(user).await?.is_some();
        let first = tx.mark_user_deleted(user, self.clock.now()).await?;
        audit::account_deleted(&mut tx, self.moment(), user).await?;
        let apply_views = agent && tx.mark_agent_deletion_views_applied(user).await?;
        tx.delete_user_attachments(user).await?;
        let mut events = Vec::new();
        if first || apply_views {
            events = deleted_direct_views(&mut tx, user, apply_views, self.moment()).await?;
        }
        tx.commit().await?;
        self.publish(events).await;
        if agent {
            self.leave_deleted_agent_groups(user).await?;
            self.forget_deleted_agent(user).await?;
        }
        Ok(())
    }

    async fn leave_deleted_agent_groups(&self, user: UserId) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        let groups = tx.conversation_overviews(user, None, 0).await?;
        tx.rollback().await?;
        for group in groups {
            if group.conversation.kind == ConversationKind::Group {
                let mut tx = self.store.begin().await?;
                let events = crate::groups::leave_on(
                    &mut tx,
                    user,
                    group.conversation.id,
                    self.moment(),
                    true,
                )
                .await?;
                if events.is_empty() {
                    tx.rollback().await?;
                } else {
                    tx.commit().await?;
                    self.publish(events).await;
                }
            }
        }
        Ok(())
    }

    /// A deleted agent's relationships end (spec 2026-11-06 agent connections D12): its
    /// waiting requests, its own requests and its contacts, both rows of each pair, except
    /// a peer's own block of it. Each peer whose row went hears `None`. Its policy, its
    /// request log, its settings, its outgoing actions, its action log and every stop that
    /// names it are forgotten (the owner is not told: the agent is gone), under the agent's
    /// user lock, so no gate, approval or stop of the agent is midway. Then one pair per
    /// transaction, under the pair lock, so it never waits for a user lock while holding
    /// one. Idempotent.
    async fn forget_deleted_agent(&self, agent: UserId) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        tx.lock_users(&[agent]).await?;
        let rows = tx.contacts_of(agent).await?;
        tx.forget_agent(agent).await?;
        tx.forget_stops(agent).await?;
        tx.commit().await?;
        for (peer, _) in rows {
            let mut tx = self.store.begin().await?;
            tx.lock_contact_pair(agent, peer).await?;
            let mut events = Vec::new();
            audit::contact_removed(&mut tx, self.moment(), (agent, peer)).await?;
            tx.delete_contact(agent, peer).await?;
            if matches!(
                tx.get_contact(peer, agent).await?,
                Some(
                    ContactState::Accepted | ContactState::RequestedOut | ContactState::RequestedIn
                )
            ) {
                tx.delete_contact(peer, agent).await?;
                events.push(Event::ContactChanged {
                    user: peer,
                    peer: agent,
                    state: None,
                });
            }
            crate::agents::owner_events(&mut tx, &mut events).await?;
            tx.commit().await?;
            self.publish(events).await;
        }
        Ok(())
    }
}

async fn deleted_direct_views<T: Tx>(
    tx: &mut T,
    user: UserId,
    hide: bool,
    at: Moment<'_>,
) -> DomainResult<Vec<Event>> {
    let mut events = Vec::new();
    for (conversation, peer) in tx.direct_peers(user).await? {
        if hide
            && tx
                .set_conversation_hidden(conversation, peer, true, at.now)
                .await?
        {
            let change = ViewChange::automatic(peer, conversation, true);
            audit::hidden(tx, at, change).await?;
        }
        let hidden = tx
            .conversation_flags(peer)
            .await?
            .into_iter()
            .any(|flags| flags.conversation_id == conversation && flags.hidden);
        events.push(Event::ConversationFlags {
            user: peer,
            conversation,
            hidden,
            peer_deleted: true,
        });
    }
    Ok(events)
}

/// Whether the other member of `user`'s direct conversation is recorded deleted.
pub(crate) async fn peer_deleted<T: Tx>(
    tx: &mut T,
    user: UserId,
    conversation: ConversationId,
) -> DomainResult<bool> {
    Ok(tx
        .conversation_flags(user)
        .await?
        .into_iter()
        .any(|flags| flags.conversation_id == conversation && flags.peer_deleted))
}
