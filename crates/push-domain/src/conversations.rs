use crate::audit::{self, Moment};
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::model::{Conversation, ConversationKind, Member, Role, direct_key};
use crate::notify::{Event, Notifier};
use crate::outgoing::{Ask, Gate, acting_agent, gate};
use crate::service::Messaging;
use crate::stops::may_talk;
use crate::store::{InsertOutcome, Store, Tx};
use crate::validation::ValidationError;

mod listing;

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Returns the direct conversation between two accepted contacts whose chat no owner
    /// stopped, creating it if needed.
    ///
    /// An agent opening a new one with someone other than its owner passes its owner's
    /// outgoing policy first (spec 2026-11-09 proactive agents §3): `NotAllowedByOwner`,
    /// or `WaitingForOwner` with the waiting action. Such a chat is `started_by_agent`.
    pub async fn open_direct(&self, me: UserId, peer: UserId) -> DomainResult<ConversationId> {
        if me == peer {
            return Err(ValidationError::SelfTarget.into());
        }
        let mut tx = self.store.begin().await?;
        tx.lock_contact_pair(me, peer).await?;
        if let Some(existing) = existing_direct(&mut tx, me, peer).await? {
            tx.rollback().await?;
            return Ok(existing);
        }

        let now = self.clock.now();
        // Both users' locks in one call, before the gate takes the agent's again.
        tx.lock_users(&[me, peer]).await?;
        let by_agent = tx.agent_owner(me).await?.is_some_and(|owner| owner != peer);
        if by_agent
            && let Some(owner) = acting_agent(&mut tx, me).await?
            && let Gate::Waiting { action, new } = gate(&mut tx, me, Ask::chat(peer), now).await?
        {
            return self.wait_for_owner(tx, owner, action, new).await;
        }
        if let Some(created) =
            create_direct(&mut tx, me, peer, by_agent, self.moment_at(now)).await?
        {
            tx.commit().await?;
            let mut events = Vec::new();
            let id = created.into_id(&mut events);
            self.publish(events).await;
            return Ok(id);
        }
        // Safety net: the pair lock already serialises callers, but if a concurrent
        // request created it first, return that one.
        tx.rollback().await?;
        let mut tx = self.store.begin().await?;
        let existing = tx.find_direct(direct_key(me, peer)).await?.ok_or_else(|| {
            DomainError::Store("direct conversation disappeared after a conflict".into())
        })?;
        tx.rollback().await?;
        Ok(existing)
    }
}

/// The direct conversation of `me` and `peer`, if there is one; `NotContact` unless they
/// are accepted contacts whose chat no owner stopped. The caller holds their pair lock.
pub(crate) async fn existing_direct<T: Tx>(
    tx: &mut T,
    me: UserId,
    peer: UserId,
) -> DomainResult<Option<ConversationId>> {
    if !may_talk(tx, me, peer).await? {
        return Err(DomainError::NotContact);
    }
    tx.find_direct(direct_key(me, peer)).await
}

/// A direct conversation just created, with the events to publish once it commits.
pub(crate) struct Created {
    id: ConversationId,
    events: Vec<Event>,
}

impl Created {
    /// The conversation, adding its events to `events`.
    pub(crate) fn into_id(self, events: &mut Vec<Event>) -> ConversationId {
        events.extend(self.events);
        self.id
    }
}

/// Creates the direct conversation of `me` and `peer`, whose locks (pair and users) the
/// caller holds. `None` when one exists already (a concurrent insert won).
pub(crate) async fn create_direct<T: Tx>(
    tx: &mut T,
    me: UserId,
    peer: UserId,
    by_agent: bool,
    at: Moment<'_>,
) -> DomainResult<Option<Created>> {
    let now = at.now;
    let conversation = Conversation {
        id: ConversationId::new(),
        kind: ConversationKind::Direct,
        direct_key: Some(direct_key(me, peer)),
        title: None,
        created_by: me,
        last_seq: 0,
        created_at: now,
        updated_at: now,
        started_by_agent: by_agent,
    };
    let id = conversation.id;
    if tx.insert_conversation(conversation).await? == InsertOutcome::Duplicate {
        return Ok(None);
    }
    for user in [me, peer] {
        tx.insert_member(Member {
            conversation_id: id,
            user_id: user,
            role: Role::Member,
            visible_from_seq: 1,
            left_at_seq: None,
            read_seq: 0,
            left_title: None,
        })
        .await?;
        for device in tx.devices_of_user(user).await? {
            tx.create_cursor_if_absent(device, id, 0).await?;
        }
    }
    let events = audit::conversation_created(tx, at, id, me).await?;
    Ok(Some(Created { id, events }))
}

pub(crate) async fn require_conversation<T: Tx>(
    tx: &mut T,
    id: ConversationId,
) -> DomainResult<Conversation> {
    tx.get_conversation(id)
        .await?
        .ok_or(DomainError::ConversationNotFound)
}

pub(crate) async fn require_member<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    user: UserId,
) -> DomainResult<Member> {
    tx.get_member(conversation, user)
        .await?
        .ok_or(DomainError::NotMember)
}
