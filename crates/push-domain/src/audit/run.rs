//! Turning audit off after it was on (C14). Every run remembers whether it has audit on.
//! A run with audit off reads that once at startup. When the last run had audit on, it
//! tells each recorded conversation, once, that it is no longer recorded.

use super::disclosure::{AuditDisclosure, AuditReason};
use super::transition::flags_of;
use super::{AuditTx, RecordingState, current};
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::groups::system_entry;
use crate::ids::{ConversationId, UserId};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};
use crate::system::SystemEvent;

/// How many recorded conversations a reconciliation reads at a time.
const BATCH: u32 = 100;

/// What a conversation's members are told when audit was turned off.
const TURNED_OFF: AuditDisclosure = AuditDisclosure {
    recorded: false,
    retention_days: 0,
    reason: AuditReason::AuditOff,
    self_opted_out: false,
};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Remembers at startup whether this run has audit on. With audit on, it writes that.
    /// With audit off, it only reads what the last run wrote, and returns whether the last
    /// run had audit on: then [`Self::reconcile_audit_off`] is due. A deployment that
    /// never turned audit on pays this one read and nothing else.
    pub async fn start_audit_run(&self) -> DomainResult<bool> {
        let mut tx = self.store.begin().await?;
        if self.audit.is_some() {
            tx.set_audit_run(true, self.clock.now()).await?;
            tx.commit().await?;
            return Ok(false);
        }
        let last = tx.audit_run().await?;
        tx.rollback().await?;
        Ok(last == Some(true))
    }

    /// With audit off, appends a "no longer recorded" entry to each conversation whose
    /// stored state is recorded, clears that state, and tells its members. Then it writes
    /// that audit is off. Each conversation changes in a transaction of its own, so a
    /// reconciliation that stops halfway goes on at the next start. Returns how many
    /// conversations it told. With audit on it does nothing.
    pub async fn reconcile_audit_off(&self) -> DomainResult<usize> {
        if self.audit.is_some() {
            return Ok(0);
        }
        let mut told = 0;
        loop {
            let mut tx = self.store.begin().await?;
            let recorded = tx.recorded_conversations(BATCH).await?;
            tx.rollback().await?;
            if recorded.is_empty() {
                break;
            }
            for conversation in recorded {
                self.stop_recording(conversation).await?;
                told += 1;
            }
        }
        let mut tx = self.store.begin().await?;
        tx.set_audit_run(false, self.clock.now()).await?;
        tx.commit().await?;
        Ok(told)
    }

    /// Marks one conversation as no longer recorded, under its lock.
    async fn stop_recording(&self, conversation: ConversationId) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        tx.lock_audit_conversation(conversation).await?;
        let state = tx.audit_recording(conversation).await?;
        if !state.is_some_and(|state| state.recorded) {
            return tx.rollback().await;
        }
        let now = self.clock.now();
        let stopped = RecordingState {
            recorded: false,
            snapshot_due: false,
        };
        tx.set_audit_recording(conversation, stopped, now).await?;
        let members = tx.members(conversation).await?;
        let users: Vec<UserId> = current(&members).iter().map(|row| row.user_id).collect();
        if users.is_empty() {
            return tx.commit().await;
        }
        let event = SystemEvent::AuditRecording {
            actor: UserId(uuid::Uuid::nil()),
            recorded: false,
            retention_days: 0,
            reason: AuditReason::AuditOff,
        };
        let seq = tx.next_seq(conversation, now).await?;
        tx.insert_entry(system_entry(conversation, seq, &event, now))
            .await?;
        let events = told_off(&mut tx, conversation, users).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(())
    }
}

/// The events that wake `users` for the entry and give each the flags of audit turned
/// off.
async fn told_off<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    users: Vec<UserId>,
) -> DomainResult<Vec<Event>> {
    let flags = flags_of(tx, conversation, &users, |_| TURNED_OFF).await?;
    let mut events = vec![Event::EntriesAvailable { users }];
    events.extend(flags);
    Ok(events)
}
