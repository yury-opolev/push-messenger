//! Recording chat changes for the audit trail (docs/audit-trail.md).
//!
//! With audit on, a change queues its record in its own transaction. A change in a
//! conversation does so only when the conversation rule says the conversation is recorded.
//! With audit off, nothing here runs and nothing is stored.

mod accessed;
mod agent_actions;
#[cfg(test)]
mod agent_actions_tests;
mod allowed;
mod attachment_copy;
#[cfg(test)]
pub(crate) mod attachment_copy_tests;
mod backfill;
#[cfg(test)]
mod backfill_tests;
mod backfill_tx;
mod calls;
mod computers;
mod contacts;
mod conversations;
#[cfg(test)]
mod correlation_tests;
mod disclosure;
#[cfg(test)]
mod disclosure_tests;
mod invites;
mod opt_out;
mod records;
mod rule;
mod run;
mod scanned;
#[cfg(test)]
mod sink_tests;
mod status;
mod system;
#[cfg(test)]
mod tests;
mod transition;
mod tx;
mod views;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use push_audit::AuditConfig;
use push_audit::record::{
    Actor, AuditRecord, Body, Correlation, Member as RecordMember, Payload, RecordKind, Timestamp,
};
use uuid::Uuid;

pub use agent_actions::{AgentActionBatch, AgentEvent};
pub(crate) use allowed::{action_held, connection_policy, held_action, policies};
pub use attachment_copy::object_name as attachment_object_name;
pub use backfill::{BACKFILL_MIN_BOUND, BackfillStep};
pub use backfill_tx::{AuditBackfillTx, BackfillCursor, BackfillProgress, BackfillState};
pub(crate) use calls::call_ended;
pub(crate) use computers::computer_changed;
pub(crate) use contacts::{
    ContactStep, Request, contact_changed, contact_removed, contact_requested,
};
pub(crate) use conversations::{conversation_created, group_changed};
pub use disclosure::{AuditDisclosure, AuditReason, AuditSelf};
pub(crate) use invites::{invite_issued, invite_revoked};
pub(crate) use records::{changed, sent};
pub use run::{AuditSweep, OffCheck, Stopped, Swept};
pub(crate) use scanned::attachment_scanned;
pub(crate) use status::notice_changed;
pub(crate) use system::{Moment, account_deleted, agent_enrolled, lock_conversation};
pub use tx::{
    AgentVersions, AuditMember, AuditRun, AuditStart, AuditTx, MemberView, OptOutChange, OutboxRow,
    RecordedMessage, RecordingState, decode_record, encode_record,
};
pub(crate) use views::{ViewChange, hidden};

use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::{Entry, Member};
use crate::service::Messaging;
use crate::store::Tx;

/// The effective audit settings and their version.
#[derive(Debug, Clone)]
pub struct AuditSettings {
    config: AuditConfig,
    version: String,
}

impl AuditSettings {
    pub fn new(config: AuditConfig) -> Self {
        let version = config.version().to_string();
        Self { config, version }
    }

    pub fn config(&self) -> &AuditConfig {
        &self.config
    }

    /// The version that every record refers to.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Whether `include` selects the kind's family. A kind without a family is always on.
    fn includes(&self, kind: RecordKind) -> bool {
        kind.family()
            .is_none_or(|family| self.config.include.contains(&family))
    }
}

impl<S, C, N> Messaging<S, C, N> {
    /// The same service, recording for the audit trail as `settings` say. Settings that
    /// turn audit off record nothing, as without this call.
    pub fn with_audit(mut self, settings: AuditSettings) -> Self {
        self.audit = settings.config.enabled.then(|| Arc::new(settings));
        self
    }

    /// Whether the service records for the audit trail.
    pub fn audit_enabled(&self) -> bool {
        self.audit.is_some()
    }

    /// Whether audit is on with `backfill: true`, so the backfill may run.
    pub fn backfill_enabled(&self) -> bool {
        self.audit
            .as_deref()
            .is_some_and(|settings| settings.config().backfill)
    }

    /// The time now, with the audit settings that a change records under.
    pub(crate) fn moment(&self) -> Moment<'_>
    where
        C: crate::clock::Clock,
    {
        self.moment_at(self.clock.now())
    }

    /// `now`, with the audit settings that a change records under.
    pub(crate) fn moment_at(&self, now: DateTime<Utc>) -> Moment<'_> {
        Moment {
            now,
            audit: self.audit.as_deref(),
        }
    }
}

/// A change the rule records, with the members its record needs.
struct Recording<'members> {
    conversation: ConversationId,
    /// The audit state of at least the actor.
    states: Vec<AuditMember>,
    /// Every member row of the conversation.
    members: &'members [Member],
}

/// The current members, by user id.
fn current(members: &[Member]) -> Vec<&Member> {
    let mut current: Vec<&Member> = members.iter().filter(|row| row.is_current()).collect();
    current.sort_by_key(|row| row.user_id);
    current
}

/// What the rule says of a conversation at a change.
struct Evaluation<'members> {
    recording: Recording<'members>,
    /// Whether the rule records the conversation now.
    recorded: bool,
    /// Whether that differs from the stored state: the conversation started or stopped
    /// being recorded, and its members are told ([`transition::announce`]).
    changed: bool,
}

/// Whether the rule records a conversation of these member rows, with the opt-outs that
/// count now.
async fn recorded_among<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    members: &[Member],
) -> DomainResult<bool> {
    let users: Vec<_> = current(members).iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    Ok(rule::is_recorded(&settings.config, &states))
}

/// Applies the rule to the current members of `conversation` and keeps its recording
/// state. Becoming recorded makes the members list due on the next record queued. The
/// stored state only manages that list: whether a change is recorded comes from the
/// members and opt-outs, never from the stored state. The first evaluation always stores a
/// state, recorded or not: it stamps where the conversation's history ends (the backfill).
async fn evaluate<'members, T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    conversation: ConversationId,
    members: &'members [Member],
    at: DateTime<Utc>,
) -> DomainResult<Evaluation<'members>> {
    let users: Vec<_> = current(members).iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    let recorded = rule::is_recorded(&settings.config, &states);
    let previous = tx.audit_recording(conversation).await?;
    let changed = recorded != previous.is_some_and(|state| state.recorded);
    if changed || previous.is_none() {
        let snapshot_due = recorded || previous.is_some_and(|state| state.snapshot_due);
        let state = RecordingState {
            recorded,
            snapshot_due,
        };
        tx.set_audit_recording(conversation, state, at).await?;
    }
    let recording = Recording {
        conversation,
        states,
        members,
    };
    Ok(Evaluation {
        recording,
        recorded,
        changed,
    })
}

/// Whether the conversation's next record is due to list its members. Clears the flag.
async fn take_due<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    at: DateTime<Utc>,
) -> DomainResult<bool> {
    let state = tx.audit_recording(conversation).await?;
    let Some(state) = state.filter(|state| state.snapshot_due) else {
        return Ok(false);
    };
    let cleared = RecordingState {
        snapshot_due: false,
        ..state
    };
    tx.set_audit_recording(conversation, cleared, at).await?;
    Ok(true)
}

/// The current members with their kinds and roles, as a record lists them.
async fn members_list<T: Tx>(
    tx: &mut T,
    recording: &Recording<'_>,
) -> DomainResult<Vec<RecordMember>> {
    members_now(tx, recording.members).await
}

/// The current members among these rows, as a record lists them.
async fn members_now<T: Tx>(tx: &mut T, members: &[Member]) -> DomainResult<Vec<RecordMember>> {
    let current = current(members);
    let users: Vec<_> = current.iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    Ok(rule::members_at_time(&current, &states))
}

/// The members list, when the conversation's next record is due to carry it. Clears the
/// flag, so only the first record queued carries it.
async fn take_snapshot<T: Tx>(
    tx: &mut T,
    recording: &Recording<'_>,
    at: DateTime<Utc>,
) -> DomainResult<Option<Vec<RecordMember>>> {
    if !take_due(tx, recording.conversation, at).await? {
        return Ok(None);
    }
    Ok(Some(members_list(tx, recording).await?))
}

/// Queues `record`, or refuses and counts it while the outbox holds `buffer.maxRecords`
/// records. The chat change still commits then. The trail's own kinds, which have no
/// family, never count and are never refused. Returns whether the record was queued.
async fn offer<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    record: &AuditRecord,
) -> DomainResult<bool> {
    let counted = record.body.kind().family().is_some();
    let bound = counted.then_some(settings.config.buffer.max_records);
    tx.queue_audit_record(record, bound).await
}

/// [`offer`] for a change that goes on whether or not its record was queued.
async fn enqueue<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    record: &AuditRecord,
) -> DomainResult<()> {
    offer(tx, settings, record).await.map(drop)
}

/// Queues the record of `entry`, the entry the change appended, with `payload`. Returns
/// whether it was queued.
async fn queue<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    entry: &Entry,
    queued: impl Into<Queued>,
) -> DomainResult<bool> {
    let Queued {
        payload,
        correlation,
    } = queued.into();
    let members_at_time = take_snapshot(tx, recording, entry.server_ts).await?;
    let mut actor = rule::actor(&recording.states, entry.sender_id);
    actor.device_id = entry.sender_device_id.map(|device| device.0);
    let draft = Draft {
        actor,
        at: entry.server_ts,
        conversation: Some(entry.conversation_id),
        members_at_time,
        payload,
    };
    let mut record = draft.build(settings);
    record.client_ts = entry.client_ts.map(Timestamp);
    record.correlation = correlation;
    offer(tx, settings, &record).await
}

/// The payload of a record and the correlation ids it carries.
struct Queued {
    payload: Payload,
    correlation: Option<Correlation>,
}

impl From<Payload> for Queued {
    fn from(payload: Payload) -> Self {
        Queued {
            payload,
            correlation: None,
        }
    }
}

/// A record before its id and settings are added.
struct Draft {
    actor: Actor,
    at: DateTime<Utc>,
    conversation: Option<ConversationId>,
    members_at_time: Option<Vec<RecordMember>>,
    payload: Payload,
}

impl Draft {
    /// A record of no conversation.
    fn new(actor: Actor, at: DateTime<Utc>, payload: Payload) -> Draft {
        Draft {
            actor,
            at,
            conversation: None,
            members_at_time: None,
            payload,
        }
    }

    fn build(self, settings: &AuditSettings) -> AuditRecord {
        AuditRecord {
            id: Uuid::now_v7(),
            occurred_at: Timestamp(self.at),
            client_ts: None,
            actor: self.actor,
            conversation_id: self.conversation.map(|conversation| conversation.0),
            members_at_time: self.members_at_time,
            correlation: None,
            config_version: settings.version.clone(),
            policy_version: None,
            body: Body::Plain(self.payload),
        }
    }
}

/// `user` as the actor of a record: an agent with its owner, or a person.
async fn actor_of<T: Tx>(tx: &mut T, user: UserId) -> DomainResult<Actor> {
    let states = tx.audit_members(&[user]).await?;
    Ok(rule::actor(&states, user))
}
