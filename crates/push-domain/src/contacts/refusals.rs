//! Contact requests that are refused at once, and the pause of a sender who is refused often
//! (docs/contact-requests.md).
//!
//! A new request is refused when the person blocked the sender, when an agent's policy says no,
//! and when the id is unknown or its account deleted. The sender gets one answer for all of
//! these, after the same steps, so it does not say which one applies.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::agents::{Resolution, resolve};
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::model::{AgentPolicy, ContactState};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::sessions::{is_session, resolve_for_session};
use crate::store::{Store, Tx};

/// Waiting requests that nobody can answer, removed per sweep.
const UNANSWERABLE_BATCH: u32 = 1_000;

/// When a sender of contact requests is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContactRequestLimits {
    /// How many refused or declined requests start a pause. 0: there is no pause.
    pub refused_max: u32,
    /// The time in which they count.
    pub period: TimeDelta,
    /// How long the pause lasts.
    pub pause: TimeDelta,
}

impl Default for ContactRequestLimits {
    /// No pause.
    fn default() -> Self {
        Self {
            refused_max: 0,
            period: TimeDelta::hours(24),
            pause: TimeDelta::hours(48),
        }
    }
}

/// What the store keeps of refused requests and pauses.
#[async_trait]
pub trait ContactRefusalTx: Send {
    /// Logs a refused request of `sender` at `at` and forgets those at `since` or earlier.
    /// Returns how many are left, this one included.
    async fn log_contact_refusal(
        &mut self,
        sender: UserId,
        at: DateTime<Utc>,
        since: DateTime<Utc>,
    ) -> DomainResult<u32>;
    /// When the pause of `sender` ends or ended, if one is stored.
    async fn contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>>;
    /// Pauses `sender` until `until` and forgets their refused requests.
    async fn start_contact_pause(
        &mut self,
        sender: UserId,
        until: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Removes the pause of `sender`. Returns when it would have ended, if there was one.
    async fn end_contact_pause(&mut self, sender: UserId) -> DomainResult<Option<DateTime<Utc>>>;
    /// Forgets the refused requests at `since` or earlier and the pauses that ended by `now`.
    async fn prune_contact_refusals(
        &mut self,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> DomainResult<()>;
    /// Up to `limit` requests, as sender and peer, that nobody can answer: the sender's row is
    /// `RequestedOut` and the peer has no `RequestedIn` row for it. Takes no lock, so look again
    /// under the pair lock before changing one.
    async fn unanswerable_requests(&mut self, limit: u32) -> DomainResult<Vec<(UserId, UserId)>>;
}

/// What becomes of a new request.
pub(super) struct Answer {
    pub(super) resolution: Resolution,
    /// The policy of the agent asked, when it decided.
    pub(super) policy: Option<AgentPolicy>,
    /// An agent refused it, and not a block.
    pub(super) by_agent: bool,
}

/// Decides a new request of `from` to `to`. `can_reach`: `to` is a verified user who did not
/// block `from`. It always reads the same things, so the time it takes does not tell why a
/// request is refused.
pub(super) async fn decide<T: Tx>(
    tx: &mut T,
    (from, to): (UserId, UserId),
    can_reach: bool,
) -> DomainResult<Answer> {
    let deleted = tx.is_user_deleted(to).await?;
    let owner = tx.agent_owner(to).await?;
    let is_session = is_session(tx, to).await?;
    let mut policy = None;
    let resolution = match owner {
        Some(owner) if is_session => resolve_for_session(tx, (from, to), owner).await?,
        Some(owner) => resolve(tx, (from, to), owner, &mut policy).await?,
        None if deleted => Resolution::Refuse,
        None => Resolution::Hold,
    };
    let refused = resolution == Resolution::Refuse;
    Ok(Answer {
        resolution: match can_reach {
            true => resolution,
            false => Resolution::Refuse,
        },
        policy,
        by_agent: can_reach && refused && owner.is_some(),
    })
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// The same service, pausing the senders of refused contact requests by `limits`.
    pub fn with_contact_request_limits(self, limits: ContactRequestLimits) -> Self {
        Self {
            contact_request_limits: limits,
            ..self
        }
    }

    /// `ContactRequestsPaused` while `sender` is paused.
    pub(crate) async fn check_contact_pause(
        &self,
        tx: &mut S::Tx,
        sender: UserId,
    ) -> DomainResult<()> {
        let now = self.clock.now();
        match self.pause_at(tx, sender, now).await? {
            Some(until) => Err(DomainError::ContactRequestsPaused {
                until,
                retry_after_s: seconds_until(until, now),
            }),
            None => Ok(()),
        }
    }

    /// When the pause that holds `sender` at `now` ends.
    async fn pause_at(
        &self,
        tx: &mut S::Tx,
        sender: UserId,
        now: DateTime<Utc>,
    ) -> DomainResult<Option<DateTime<Utc>>> {
        if self.contact_request_limits.refused_max == 0 {
            return Ok(None);
        }
        let until = tx.contact_pause(sender).await?;
        Ok(until.filter(|until| *until > now))
    }

    /// Counts a request of `sender` that was refused or declined now, and pauses the sender
    /// when it is one too many. Nothing counts during a pause. Takes the sender's user lock,
    /// so call it before anything is queued for the audit trail.
    pub(crate) async fn count_refusal(
        &self,
        tx: &mut S::Tx,
        sender: UserId,
        events: &mut Vec<Event>,
    ) -> DomainResult<()> {
        let limits = self.contact_request_limits;
        if limits.refused_max == 0 {
            return Ok(());
        }
        tx.lock_users(&[sender]).await?;
        let now = self.clock.now();
        if self.pause_at(tx, sender, now).await?.is_some() {
            return Ok(());
        }
        let refused = tx
            .log_contact_refusal(sender, now, now - limits.period)
            .await?;
        if refused >= limits.refused_max {
            let until = now + limits.pause;
            tx.start_contact_pause(sender, until).await?;
            events.push(Event::ContactRequestsPaused {
                user: sender,
                until,
                refused,
            });
        }
        Ok(())
    }

    /// [`Self::count_refusal`] for a block of `peer`, whose request waited if the blocker's row
    /// was `previous`.
    pub(super) async fn count_blocked_request(
        &self,
        tx: &mut S::Tx,
        previous: Option<ContactState>,
        peer: UserId,
        events: &mut Vec<Event>,
    ) -> DomainResult<()> {
        match previous {
            Some(ContactState::RequestedIn) => self.count_refusal(tx, peer, events).await,
            _ => Ok(()),
        }
    }

    /// When the pause of `user`'s contact requests ends; `None` while there is none.
    pub async fn contact_requests_paused_until(
        &self,
        user: UserId,
    ) -> DomainResult<Option<DateTime<Utc>>> {
        let mut tx = self.store.begin().await?;
        let until = self.pause_at(&mut tx, user, self.clock.now()).await?;
        tx.rollback().await?;
        Ok(until)
    }

    /// Ends the pause of `user`'s contact requests, for an operator. The count starts again
    /// from zero. Returns when it would have ended; `None` when there was none.
    pub async fn end_contact_pause(&self, user: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        let mut tx = self.store.begin().await?;
        tx.lock_users(&[user]).await?;
        let until = tx.end_contact_pause(user).await?;
        tx.commit().await?;
        Ok(until.filter(|until| *until > self.clock.now()))
    }

    /// The sweeper's part for contact requests: forgets what no longer counts, and removes the
    /// waiting requests that nobody can answer, without an event. An older version stored such
    /// requests, to hide a block or an agent's refusal. Returns how many it removed.
    pub(crate) async fn sweep_contact_requests(&self) -> DomainResult<u32> {
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let since = now - self.contact_request_limits.period;
        tx.prune_contact_refusals(since, now).await?;
        let found = tx.unanswerable_requests(UNANSWERABLE_BATCH).await?;
        tx.commit().await?;
        let mut removed = 0;
        for pair in found {
            removed += u32::from(self.drop_unanswerable(pair).await?);
        }
        Ok(removed)
    }

    /// Removes the request of `(sender, peer)` if still nobody can answer it. Returns whether
    /// it did.
    async fn drop_unanswerable(&self, (sender, peer): (UserId, UserId)) -> DomainResult<bool> {
        let mut tx = self.store.begin().await?;
        tx.lock_contact_pair(sender, peer).await?;
        let lost = tx.get_contact(sender, peer).await? == Some(ContactState::RequestedOut)
            && tx.get_contact(peer, sender).await? != Some(ContactState::RequestedIn);
        if lost {
            tx.delete_contact(sender, peer).await?;
        }
        tx.commit().await?;
        Ok(lost)
    }
}

/// The whole seconds from `now` to `until`, rounded up, at least one.
fn seconds_until(until: DateTime<Utc>, now: DateTime<Utc>) -> u32 {
    let millis = (until - now).num_milliseconds().max(1);
    u32::try_from((millis + 999) / 1_000).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_rounded_up_to_whole_seconds() {
        let now = Utc::now();
        for (millis, seconds) in [
            (0, 1),
            (1, 1),
            (1_000, 1),
            (1_001, 2),
            (172_800_000, 172_800),
        ] {
            let until = now + TimeDelta::milliseconds(millis);
            assert_eq!(seconds_until(until, now), seconds, "{millis} ms");
        }
    }
}
