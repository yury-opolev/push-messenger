//! A person's own opt-out (A5). The settings decide whether people may opt out; an
//! agent's owner decides for the agent. Each change is recorded, and each conversation of
//! the person whose recording state it changes tells its members (C11).

use chrono::{DateTime, Utc};
use push_audit::record::Payload;
use push_audit::record::trail::OptOutChanged;

use super::disclosure::{AuditSelf, may_opt_out, self_status};
use super::transition::{announce, flags};
use super::{AuditMember, AuditSettings, Draft, OptOutChange, actor_of, evaluate};
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Opts `user` out of recording, or back in, and returns their status. With
    /// `opted_out` left out it only reads the status. `NotAvailable` while audit is off;
    /// `NotAllowed` unless `user` is a person and people may opt out. A refused request
    /// takes no lock.
    ///
    /// The change takes the lock of each conversation `user` is a member of, in id order,
    /// then the user's lock, as appends do. Then it lists the conversations again: a join
    /// that committed in between makes it start over, at most [`ATTEMPTS`] times, and then
    /// it is the retryable `Conflict`. It never locks a conversation after the user. Then
    /// it recomputes each conversation's recording state in the same transaction.
    pub async fn set_audit_opt_out(
        &self,
        user: UserId,
        opted_out: Option<bool>,
    ) -> DomainResult<AuditSelf> {
        let settings = self
            .audit
            .as_deref()
            .ok_or(DomainError::NotAvailable("audit is off on this server"))?;
        let Some(wanted) = opted_out else {
            return self.audit_self(user).await?.ok_or(DomainError::UnknownUser);
        };
        for _ in 0..ATTEMPTS {
            if let Some(status) = self.try_opt_out(settings, user, wanted).await? {
                return Ok(status);
            }
        }
        Err(DomainError::Conflict)
    }

    /// One attempt of [`Self::set_audit_opt_out`]; `None` when `user` joined a
    /// conversation while it waited for the locks.
    async fn try_opt_out(
        &self,
        settings: &AuditSettings,
        user: UserId,
        wanted: bool,
    ) -> DomainResult<Option<AuditSelf>> {
        let mut tx = self.store.begin().await?;
        if !may_opt_out(settings.config(), &own_state(&mut tx, user).await?) {
            return Err(DomainError::NotAllowed);
        }
        let Some(conversations) = lock_conversations(&mut tx, user).await? else {
            tx.rollback().await?;
            return Ok(None);
        };
        let state = own_state(&mut tx, user).await?;
        let changed = AuditMember {
            opted_out: wanted,
            ..state
        };
        let status = self_status(settings.config(), &changed);
        if wanted == state.opted_out {
            tx.rollback().await?;
            return Ok(Some(status));
        }
        let now = self.clock.now();
        record_change(&mut tx, settings, user, wanted, now).await?;
        let events = recompute(&mut tx, settings, (user, now), &conversations).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(Some(status))
    }
}

/// How often an opt-out starts over when its user joins conversations meanwhile.
pub(crate) const ATTEMPTS: usize = 3;

/// Locks the conversations of `user`, in id order, then `user`. `None` when `user`
/// joined another conversation in between: its lock may not be taken after the user's.
async fn lock_conversations<T: Tx>(
    tx: &mut T,
    user: UserId,
) -> DomainResult<Option<Vec<ConversationId>>> {
    let conversations = conversations_of(tx, user).await?;
    for &conversation in &conversations {
        tx.lock_audit_conversation(conversation).await?;
    }
    tx.lock_users(&[user]).await?;
    let now = conversations_of(tx, user).await?;
    let unchanged = now
        .iter()
        .all(|conversation| conversations.contains(conversation));
    Ok(unchanged.then_some(now))
}

/// The conversations `user` is a current member of, by id.
async fn conversations_of<T: Tx>(tx: &mut T, user: UserId) -> DomainResult<Vec<ConversationId>> {
    let mut conversations: Vec<ConversationId> = tx
        .memberships(user)
        .await?
        .into_iter()
        .filter(|(_, member)| member.is_current())
        .map(|(conversation, _)| conversation.id)
        .collect();
    conversations.sort();
    Ok(conversations)
}

async fn own_state<T: Tx>(tx: &mut T, user: UserId) -> DomainResult<AuditMember> {
    let states = tx.audit_members(&[user]).await?;
    states.first().copied().ok_or(DomainError::UnknownUser)
}

/// Stores the opt-out and queues its record. The record is kept whatever the rule says of
/// `user`'s conversations.
async fn record_change<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    user: UserId,
    opted_out: bool,
    at: DateTime<Utc>,
) -> DomainResult<()> {
    let change = OptOutChange {
        user,
        opted_out,
        changed_by: user,
        at,
    };
    tx.set_audit_opt_out(change).await?;
    let payload = Payload::OptOutChanged(OptOutChanged {
        subject: user.0,
        opted_out,
    });
    let record = Draft::new(actor_of(tx, user).await?, at, payload).build(settings);
    super::enqueue(tx, settings, &record).await
}

/// Recomputes the recording state of each conversation after `user`'s change at `at`.
/// Where it stays, only `user` hears the new disclosure. Returns the events to publish
/// after the commit.
async fn recompute<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    (user, at): (UserId, DateTime<Utc>),
    conversations: &[ConversationId],
) -> DomainResult<Vec<Event>> {
    let mut events = Vec::new();
    for &conversation in conversations {
        let members = tx.members(conversation).await?;
        let evaluation = evaluate(tx, settings, conversation, &members, at).await?;
        if evaluation.changed {
            events.extend(announce(tx, settings, &evaluation, Some(user), at).await?);
        } else {
            // Only the user's own `self_opted_out` changed here.
            let recording = &evaluation.recording;
            events.extend(flags(tx, settings.config(), recording, &[user]).await?);
        }
    }
    Ok(events)
}
