use push_audit::record::system::ContactChange;

use crate::agents::{Resolution, check_agent_limits, owner_events};
use crate::audit::{self, ContactStep, Request};
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ComputerId, UserId};
use crate::model::{ContactState, ContactSummary};
use crate::notify::{Event, Notifier};
use crate::outgoing::{Ask, Gate, acting_agent, gate};
use crate::presence::PresenceView;
use crate::service::Messaging;
use crate::sessions::record_agent;
use crate::store::{Store, Tx};
use crate::validation::ValidationError;

mod blocks;
mod refusals;

pub use blocks::{Block, BlockTx};
pub use refusals::{ContactRefusalTx, ContactRequestLimits};

/// Makes two users accepted contacts and returns the events of what changed.
async fn make_contacts<T: Tx>(tx: &mut T, one: UserId, other: UserId) -> DomainResult<Vec<Event>> {
    let accepted = Some(ContactState::Accepted);
    let mut events = Vec::new();
    for (me, peer) in [(one, other), (other, one)] {
        if set_contact(tx, me, peer, accepted).await? {
            events.push(contact_changed(me, peer, accepted));
        }
    }
    Ok(events)
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Trusted auth-svc enrollment, never a public contact API. Projects both verified
    /// accounts and accepts their relationship unless either side has already blocked.
    /// The durable receipt makes replays harmless, including after a later block.
    pub async fn enroll_agent(&self, owner: UserId, agent: UserId) -> DomainResult<()> {
        self.enroll(owner, agent, None).await
    }

    /// [`Self::enroll_agent`] for the agent of a session on `computer`, whose rules are
    /// narrower ([`crate::sessions`]). The mark comes with the owner, never later.
    pub async fn enroll_session_agent(
        &self,
        owner: UserId,
        agent: UserId,
        computer: ComputerId,
    ) -> DomainResult<()> {
        self.enroll(owner, agent, Some(computer)).await
    }

    async fn enroll(
        &self,
        owner: UserId,
        agent: UserId,
        computer: Option<ComputerId>,
    ) -> DomainResult<()> {
        if owner == agent {
            return Err(ValidationError::SelfTarget.into());
        }
        let mut tx = self.store.begin().await?;
        tx.lock_contact_pair(owner, agent).await?;
        let mut users = [owner, agent];
        users.sort();
        for user in users {
            tx.insert_user(user).await?;
        }
        let mut events = Vec::new();
        let enrolled = record_agent(&mut tx, (owner, agent), computer).await?;
        audit::agent_enrolled(&mut tx, self.moment(), (owner, agent), enrolled).await?;
        if enrolled {
            let blocked = tx.get_contact(owner, agent).await? == Some(ContactState::Blocked)
                || tx.get_contact(agent, owner).await? == Some(ContactState::Blocked);
            if !blocked {
                events = make_contacts(&mut tx, owner, agent).await?;
            }
        }
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// Sends a contact request. Returns the requester's resulting state.
    ///
    /// A request that cannot succeed is `ContactUnavailable` and stores no request: the user
    /// blocked the requester, the agent's policy refuses it, the id is not a verified user, or
    /// the account is deleted. One answer for all, so it never reveals which. It counts toward
    /// the requester's pause ([`ContactRequestLimits`]); while paused, a new request is
    /// `ContactRequestsPaused` before anything that depends on `to`. A requester who asks
    /// somebody whose own request waits accepts that one, paused or not.
    ///
    /// A request to an owned agent is resolved at once by the agent's policy (spec
    /// 2026-11-06 agent connections §3): accepted, held for the owner (the agent gets
    /// `RequestedIn` and the owner an [`Event::AgentContact`]), or refused. A request from an
    /// agent passes the agent's limits first (`RateLimited`).
    ///
    /// An agent's new request (its row toward `to` is absent or `RequestedIn`; `to` is not
    /// its owner) passes its owner's outgoing policy first (spec 2026-11-09 proactive
    /// agents §3): `NotAllowedByOwner`, or `WaitingForOwner` with the waiting action,
    /// before anything that depends on `to`.
    pub async fn contact_request(&self, from: UserId, to: UserId) -> DomainResult<ContactState> {
        if from == to {
            return Err(ValidationError::SelfTarget.into());
        }
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        if !tx.user_exists(from).await? {
            return Err(DomainError::UnknownUser);
        }
        tx.lock_contact_pair(from, to).await?;
        // The requester's own row only: nothing here depends on `to`.
        let mine = tx.get_contact(from, to).await?;
        if mine.is_none() {
            self.check_contact_pause(&mut tx, from).await?;
        }
        let owner = tx.agent_owner(from).await?;
        if let Some(owner) = owner.filter(|owner| *owner != to) {
            let new = matches!(mine, None | Some(ContactState::RequestedIn));
            if new && acting_agent(&mut tx, from).await?.is_some() {
                if let Gate::Waiting { action, new } =
                    gate(&mut tx, from, Ask::request(to), now).await?
                {
                    return self.wait_for_owner(tx, owner, action, new).await;
                }
            } else {
                check_agent_limits(&mut tx, from, to, now).await?;
            }
        }
        let mut events = Vec::new();
        let result = self.request_on(&mut tx, from, to, &mut events).await?;
        // A refusal is committed too: it counts.
        tx.commit().await?;
        self.publish(events).await;
        result.ok_or(DomainError::ContactUnavailable)
    }

    /// The request of [`Self::contact_request`] past the requester's gate and limits, on
    /// `tx`, which holds the pair lock. Adds the events to publish once `tx` commits to
    /// `events`. `None`: refused, which is counted and must be committed.
    pub(crate) async fn request_on(
        &self,
        tx: &mut S::Tx,
        from: UserId,
        to: UserId,
        events: &mut Vec<Event>,
    ) -> DomainResult<Option<ContactState>> {
        let known = tx.user_exists(to).await?;
        let mine = tx.get_contact(from, to).await?;
        let theirs = tx.get_contact(to, from).await?;
        let mut policy = None;
        let mut by_agent = false;
        let (result, their_new) = match (mine, theirs) {
            (Some(ContactState::Blocked), _) => return Err(DomainError::Blocked),
            (Some(ContactState::Accepted), _) => (Some(ContactState::Accepted), theirs),
            (_, Some(ContactState::RequestedOut)) => {
                (Some(ContactState::Accepted), Some(ContactState::Accepted))
            }
            // Already pending: a repeated request changes nothing.
            (_, Some(ContactState::RequestedIn)) => (Some(ContactState::RequestedOut), theirs),
            _ => {
                let can_reach = known && theirs != Some(ContactState::Blocked);
                let answer = refusals::decide(tx, (from, to), can_reach).await?;
                (policy, by_agent) = (answer.policy, answer.by_agent);
                match answer.resolution {
                    Resolution::Accept => {
                        (Some(ContactState::Accepted), Some(ContactState::Accepted))
                    }
                    Resolution::Hold => (
                        Some(ContactState::RequestedOut),
                        Some(ContactState::RequestedIn),
                    ),
                    Resolution::Refuse => (None, theirs),
                }
            }
        };
        if result.is_none() {
            self.count_refusal(tx, from, events).await?;
        }
        if !known {
            return Ok(None);
        }
        let request = Request::new((from, to), (mine, theirs), (result, by_agent), policy);
        audit::contact_requested(tx, self.moment(), &request).await?;
        let mut changed = Vec::new();
        for (owner, peer, state) in [(from, to, result), (to, from, their_new)] {
            if set_contact(tx, owner, peer, state).await? {
                changed.push(contact_changed(owner, peer, state));
            }
        }
        owner_events(tx, &mut changed).await?;
        events.extend(changed);
        Ok(result)
    }

    /// Accepts a request that `peer` sent to `me`. An agent's requests are its owner's to
    /// decide: an agent gets `OwnerDecides`.
    pub async fn contact_accept(&self, me: UserId, peer: UserId) -> DomainResult<()> {
        if self.is_owned_agent(me).await? {
            return Err(DomainError::OwnerDecides);
        }
        self.accept_as(me, peer, false).await
    }

    /// Accepts the request for `me`, or for `me`'s owner `by_owner`.
    pub(crate) async fn accept_as(
        &self,
        me: UserId,
        peer: UserId,
        by_owner: bool,
    ) -> DomainResult<()> {
        let Some(mut tx) = self.begin_pair(me, peer).await? else {
            return Err(DomainError::NoPendingRequest);
        };
        if tx.get_contact(me, peer).await? != Some(ContactState::RequestedIn) {
            return Err(DomainError::NoPendingRequest);
        }
        let accepted = Some(ContactState::Accepted);
        let mut events = Vec::new();
        for (owner, other) in [(me, peer), (peer, me)] {
            if set_contact(&mut tx, owner, other, accepted).await? {
                events.push(contact_changed(owner, other, accepted));
            }
        }
        let step = ContactStep::new(me, peer, ContactChange::Accepted).owner_if(by_owner);
        audit::contact_changed(&mut tx, self.moment(), step).await?;
        owner_events(&mut tx, &mut events).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// Declines a request that `peer` sent to `me`.
    ///
    /// The requester's pending request disappears without an event: a decline must look
    /// the same to them as a block. It counts toward the requester's pause. An agent gets
    /// `OwnerDecides`.
    pub async fn contact_decline(&self, me: UserId, peer: UserId) -> DomainResult<()> {
        if self.is_owned_agent(me).await? {
            return Err(DomainError::OwnerDecides);
        }
        self.decline_as(me, peer, false).await
    }

    /// Declines the request for `me`, or for `me`'s owner `by_owner`.
    pub(crate) async fn decline_as(
        &self,
        me: UserId,
        peer: UserId,
        by_owner: bool,
    ) -> DomainResult<()> {
        let Some(mut tx) = self.begin_pair(me, peer).await? else {
            return Err(DomainError::NoPendingRequest);
        };
        if tx.get_contact(me, peer).await? != Some(ContactState::RequestedIn) {
            return Err(DomainError::NoPendingRequest);
        }
        set_contact(&mut tx, me, peer, None).await?;
        if tx.get_contact(peer, me).await? == Some(ContactState::RequestedOut) {
            set_contact(&mut tx, peer, me, None).await?;
        }
        let mut events = vec![contact_changed(me, peer, None)];
        self.count_refusal(&mut tx, peer, &mut events).await?;
        let step = ContactStep::new(me, peer, ContactChange::Declined).owner_if(by_owner);
        audit::contact_changed(&mut tx, self.moment(), step).await?;
        owner_events(&mut tx, &mut events).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// Blocks `peer`. Ends any contact; `peer`'s side is removed unless they also block.
    /// `peer` is never told. A waiting request of `peer` counts as declined. Blocking an id that is not a verified user stores nothing.
    /// Blocking an accepted contact also publishes `Unknown` presence both ways, after the
    /// commit, so a presence read that still saw the pair as contacts cannot be answered
    /// after it. Both users' locks are held until the commit, so no announcement can follow
    /// it with a stale state (see [`Self::announce_presence`]): one already under way
    /// published before the block took the lock, and a later one leaves the pair out.
    ///
    /// An agent may not block its owner (`NotAllowed`) nor a user whose request waits for
    /// its owner (`OwnerDecides`: that would decline it). A block that its owner set stays the
    /// owner's.
    pub async fn contact_block(&self, me: UserId, peer: UserId) -> DomainResult<()> {
        self.block(me, peer, false).await
    }

    /// The owner's block for its agent `me`: no agent rule applies. A block that the agent has
    /// already becomes the owner's.
    pub(crate) async fn block_as(&self, me: UserId, peer: UserId) -> DomainResult<()> {
        self.block(me, peer, true).await
    }

    async fn block(&self, me: UserId, peer: UserId, by_owner: bool) -> DomainResult<()> {
        let Some(mut tx) = self.begin_pair(me, peer).await? else {
            if !by_owner {
                let mut tx = self.store.begin().await?;
                let owner = tx.agent_owner(me).await?;
                tx.rollback().await?;
                if owner == Some(peer) {
                    return Err(DomainError::NotAllowed);
                }
            }
            return Ok(());
        };
        if !by_owner {
            // Checked under the pair lock, so no request can arrive in between.
            blocks::check_block(&mut tx, me, peer).await?;
        }
        tx.lock_users(&[me, peer]).await?;
        let blocked = Some(ContactState::Blocked);
        let mut events = Vec::new();
        // The block records whether `me` could see `peer` until now, so that blocking a
        // stranger never makes them visible. A block already in place keeps its record.
        let previous = tx.get_contact(me, peer).await?;
        let theirs = tx.get_contact(peer, me).await?;
        // Accepted contacts saw each other's presence; the block ends that both ways. Each
        // side gets the same `Unknown` an opt-out gives, so the blocked user learns nothing.
        let presence_ended =
            previous == Some(ContactState::Accepted) && theirs == Some(ContactState::Accepted);
        if previous != blocked {
            // A request either way or an accepted contact showed them.
            let block = Block {
                sees_peer: previous.is_some(),
                by_owner,
            };
            tx.put_block(me, peer, block).await?;
            self.count_blocked_request(&mut tx, previous, peer, &mut events)
                .await?;
            events.push(contact_changed(me, peer, blocked));
        }
        let is_new = previous != blocked || by_owner && tx.claim_block(me, peer).await?;
        if is_new {
            let step = ContactStep::new(me, peer, ContactChange::Blocked).owner_if(by_owner);
            audit::contact_changed(&mut tx, self.moment(), step).await?;
        }
        // The blocked side (and, for an agent, its owner) hears nothing: a block looks
        // like a decline.
        if theirs != blocked {
            set_contact(&mut tx, peer, me, None).await?;
        }
        owner_events(&mut tx, &mut events).await?;
        tx.commit().await?;
        let mut published: Vec<Event> = Vec::new();
        if presence_ended {
            published.extend([(peer, me), (me, peer)].into_iter().map(|(to, user)| {
                Event::Presence {
                    to: vec![to],
                    user,
                    view: PresenceView::Unknown,
                }
            }));
        }
        published.extend(events);
        self.publish(published).await;
        Ok(())
    }

    /// Removes a block. The user it held off may ask again. An agent gets `OwnerDecides` for a
    /// block that its owner set, or that nobody noted who set.
    pub async fn contact_unblock(&self, me: UserId, peer: UserId) -> DomainResult<()> {
        self.unblock_as(me, peer, false).await
    }

    /// Removes `me`'s block, for `me` or for `me`'s owner `by_owner`.
    pub(crate) async fn unblock_as(
        &self,
        me: UserId,
        peer: UserId,
        by_owner: bool,
    ) -> DomainResult<()> {
        let Some(mut tx) = self.begin_pair(me, peer).await? else {
            return Ok(());
        };
        let mut events = Vec::new();
        if tx.get_contact(me, peer).await? == Some(ContactState::Blocked) {
            if !by_owner {
                blocks::check_lift(&mut tx, me, peer).await?;
            }
            set_contact(&mut tx, me, peer, None).await?;
            let step = ContactStep::new(me, peer, ContactChange::Unblocked).owner_if(by_owner);
            audit::contact_changed(&mut tx, self.moment(), step).await?;
            events.push(contact_changed(me, peer, None));
        }
        owner_events(&mut tx, &mut events).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }

    /// `me`'s view of the relationship with `peer`.
    pub async fn contact_state(
        &self,
        me: UserId,
        peer: UserId,
    ) -> DomainResult<Option<ContactState>> {
        let mut tx = self.store.begin().await?;
        let state = tx.get_contact(me, peer).await?;
        tx.rollback().await?;
        Ok(state)
    }

    /// Every relationship `user` has, as they see it, sorted by peer. Includes the users
    /// they have blocked; never shows that someone blocked them.
    pub async fn list_contacts(&self, user: UserId) -> DomainResult<Vec<ContactSummary>> {
        let mut tx = self.store.begin().await?;
        let rows = tx.contacts_of(user).await?;
        tx.rollback().await?;
        let mut contacts: Vec<ContactSummary> = rows
            .into_iter()
            .map(|(user_id, state)| ContactSummary { user_id, state })
            .collect();
        contacts.sort_by_key(|contact| contact.user_id);
        Ok(contacts)
    }

    /// The users among `candidates` whose profiles `user` may see (spec §5.5): `user`
    /// themselves, everyone they share or shared a conversation with, and the peers of
    /// their contact rows as they see them: requests they received or sent and accepted
    /// contacts, and users they blocked, but only if they could see that user when they
    /// blocked them (their row was a waiting request, an accepted contact or a block that
    /// counted). Blocking a stranger grants nothing, or the stranger's own block would
    /// reveal whoever blocked them. Sorted, without duplicates.
    ///
    /// A sent request shows its receiver only while it waits: a block or a decline ends it.
    /// Someone who blocked `user` stays hidden unless they share a conversation.
    pub async fn visible_users(
        &self,
        user: UserId,
        candidates: &[UserId],
    ) -> DomainResult<Vec<UserId>> {
        let mut tx = self.store.begin().await?;
        let mut visible = tx.related_users(user, candidates).await?;
        tx.rollback().await?;
        if candidates.contains(&user) {
            visible.push(user);
        }
        visible.sort();
        visible.dedup();
        Ok(visible)
    }

    /// Begins a transaction for an operation of `me` on `peer`, two distinct users. `None`
    /// when `peer` is not a verified user: the operation then answers as it would for a
    /// user `me` has no relationship with, so no answer reveals which ids exist (spec
    /// §5.5). An unknown `me` is `UnknownUser`: the gateway only acts for known devices.
    pub(crate) async fn begin_pair(&self, me: UserId, peer: UserId) -> DomainResult<Option<S::Tx>> {
        if me == peer {
            return Err(ValidationError::SelfTarget.into());
        }
        let mut tx = self.store.begin().await?;
        if !tx.user_exists(me).await? {
            return Err(DomainError::UnknownUser);
        }
        if !tx.user_exists(peer).await? {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.lock_contact_pair(me, peer).await?;
        Ok(Some(tx))
    }
}

/// Whether both directions are `Accepted`.
pub(crate) async fn are_contacts<T: Tx>(tx: &mut T, a: UserId, b: UserId) -> DomainResult<bool> {
    Ok(tx.get_contact(a, b).await? == Some(ContactState::Accepted)
        && tx.get_contact(b, a).await? == Some(ContactState::Accepted))
}

/// Writes `owner`'s view of `peer`; `None` removes it. Returns whether it changed.
pub(crate) async fn set_contact<T: Tx>(
    tx: &mut T,
    owner: UserId,
    peer: UserId,
    state: Option<ContactState>,
) -> DomainResult<bool> {
    if tx.get_contact(owner, peer).await? == state {
        return Ok(false);
    }
    match state {
        Some(state) => tx.put_contact(owner, peer, state).await?,
        None => tx.delete_contact(owner, peer).await?,
    }
    Ok(true)
}

pub(crate) fn contact_changed(user: UserId, peer: UserId, state: Option<ContactState>) -> Event {
    Event::ContactChanged { user, peer, state }
}
