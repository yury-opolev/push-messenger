//! Turning audit off after it was on (C14). Every run remembers whether it has audit on.
//! A run with audit off reads that once at startup. When the last run had audit on, it
//! sweeps: it tells each recorded conversation, once, that it is no longer recorded.
//!
//! Replicas of a rolling update may disagree. Each run with audit on starts a new
//! generation, and a sweep holds to the one it claimed: each step locks the row for share
//! and stops when another generation started. So the deployment converges once every
//! replica has one setting.

use super::disclosure::{AuditDisclosure, AuditReason};
use super::transition::flags_of;
use super::{AuditRun, AuditTx, RecordingState, current};
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::groups::system_entry;
use crate::ids::{ConversationId, UserId};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};
use crate::system::SystemEvent;

/// How many recorded conversations a sweep reads at a time.
const BATCH: u32 = 100;

/// What a conversation's members are told when audit was turned off.
const TURNED_OFF: AuditDisclosure = AuditDisclosure {
    recorded: false,
    retention_days: 0,
    reason: AuditReason::AuditOff,
    self_opted_out: false,
};

/// The sweep of one generation, claimed by a run with audit off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditSweep {
    generation: i64,
}

impl AuditSweep {
    /// Whether the run row still says that audit is off in this sweep's generation.
    fn holds(self, run: Option<AuditRun>) -> bool {
        run.is_some_and(|run| !run.enabled && run.generation == self.generation)
    }
}

/// How a sweep ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swept {
    /// Every recorded conversation was told, and the sweep is marked done.
    Done,
    /// A run with audit on started another generation: this sweep stopped.
    Fenced,
    /// Conversations became recorded again meanwhile, by a replica that still has audit
    /// on. Sweep again later.
    Again,
}

/// What one batch of a sweep did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    /// Conversations told that they are no longer recorded.
    pub told: usize,
    /// The sweep stopped because another generation started.
    pub fenced: bool,
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Remembers at startup whether this run has audit on. With audit on, it starts a new
    /// generation. With audit off, it reads what the runs remember, and when the last run
    /// had audit on, or its sweep did not finish, it claims the sweep. A deployment that
    /// never turned audit on pays this one read and nothing else.
    pub async fn start_audit_run(&self) -> DomainResult<Option<AuditSweep>> {
        let mut tx = self.store.begin().await?;
        let now = self.clock.now();
        if self.audit.is_some() {
            tx.begin_audit_on(now).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let due = tx
            .audit_run()
            .await?
            .filter(|run| run.enabled || !run.swept);
        let Some(run) = due else {
            tx.rollback().await?;
            return Ok(None);
        };
        let claimed = tx.claim_audit_off(run.generation, now).await?;
        tx.commit().await?;
        Ok(claimed.then_some(AuditSweep {
            generation: run.generation,
        }))
    }

    /// Sweeps: tells recorded conversations in batches until none is left, then marks the
    /// sweep done. Each conversation changes in a transaction of its own, so a sweep that
    /// stops halfway goes on at the next start.
    pub async fn reconcile_audit_off(&self, sweep: AuditSweep) -> DomainResult<Swept> {
        loop {
            let stopped = self.stop_recorded(sweep, BATCH).await?;
            if stopped.fenced {
                return Ok(Swept::Fenced);
            }
            if stopped.told == 0 {
                return self.finish_audit_sweep(sweep).await;
            }
        }
    }

    /// Tells at most `limit` recorded conversations that they are no longer recorded,
    /// appending a "no longer recorded" entry, clearing the state and telling the members.
    pub async fn stop_recorded(&self, sweep: AuditSweep, limit: u32) -> DomainResult<Stopped> {
        let mut tx = self.store.begin().await?;
        let recorded = tx.recorded_conversations(limit).await?;
        tx.rollback().await?;
        let mut told = 0;
        for conversation in recorded {
            if !self.stop_recording(sweep, conversation).await? {
                return Ok(Stopped { told, fenced: true });
            }
            told += 1;
        }
        Ok(Stopped {
            told,
            fenced: false,
        })
    }

    /// Marks the sweep done, if its generation still holds and nothing is recorded.
    pub async fn finish_audit_sweep(&self, sweep: AuditSweep) -> DomainResult<Swept> {
        let mut tx = self.store.begin().await?;
        if !sweep.holds(tx.lock_audit_run().await?) {
            tx.rollback().await?;
            return Ok(Swept::Fenced);
        }
        if !tx
            .finish_audit_off(sweep.generation, self.clock.now())
            .await?
        {
            tx.rollback().await?;
            return Ok(Swept::Again);
        }
        tx.commit().await?;
        Ok(Swept::Done)
    }

    /// Marks one conversation as no longer recorded, under the run row's share lock and
    /// the conversation's lock. `false` when the sweep's generation no longer holds.
    async fn stop_recording(
        &self,
        sweep: AuditSweep,
        conversation: ConversationId,
    ) -> DomainResult<bool> {
        let mut tx = self.store.begin().await?;
        if !sweep.holds(tx.lock_audit_run().await?) {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.lock_audit_conversation(conversation).await?;
        let state = tx.audit_recording(conversation).await?;
        if !state.is_some_and(|state| state.recorded) {
            tx.rollback().await?;
            return Ok(true);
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
            tx.commit().await?;
            return Ok(true);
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
        Ok(true)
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
