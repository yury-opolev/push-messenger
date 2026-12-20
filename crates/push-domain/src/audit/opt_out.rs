//! A person's own opt-out (A5). The settings decide whether people may opt out; an
//! agent's owner decides for the agent. Each change is recorded, and each conversation of
//! the person whose recording state it changes tells its members (C11).

use chrono::{DateTime, Utc};
use push_audit::record::Payload;
use push_audit::record::trail::OptOutChanged;

use super::disclosure::{AuditSelf, may_opt_out, self_status};
use super::transition::announce;
use super::{
    AuditMember, AuditSettings, AuditTx, Draft, OptOutChange, actor_of, current, evaluate,
};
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
    /// `NotAllowed` unless `user` is a person and people may opt out.
    ///
    /// The change takes the lock of each conversation `user` is a member of, in id order,
    /// before the user's lock, as appends do. Then it recomputes each conversation's
    /// recording state in the same transaction.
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
        let mut tx = self.store.begin().await?;
        let conversations = conversations_of(&mut tx, user).await?;
        for &conversation in &conversations {
            tx.lock_audit_conversation(conversation).await?;
        }
        tx.lock_users(&[user]).await?;
        let state = own_state(&mut tx, user).await?;
        if !may_opt_out(settings.config(), &state) {
            return Err(DomainError::NotAllowed);
        }
        let changed = AuditMember {
            opted_out: wanted,
            ..state
        };
        if wanted == state.opted_out {
            tx.rollback().await?;
            return Ok(self_status(settings.config(), &changed));
        }
        let now = self.clock.now();
        record_change(&mut tx, settings, user, wanted, now).await?;
        let events = recompute(&mut tx, settings, (user, now), &conversations).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(self_status(settings.config(), &changed))
    }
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
    tx.queue_audit_record(&record).await
}

/// Recomputes the recording state of each conversation after `user`'s change at `at`.
/// Returns the events to publish after the commit.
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
        let told = announce(tx, settings, &evaluation, Some(user), at).await?;
        if !told.is_empty() {
            let users = current(&members).iter().map(|row| row.user_id).collect();
            events.push(Event::EntriesAvailable { users });
        }
        events.extend(told);
    }
    Ok(events)
}
