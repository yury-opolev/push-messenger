//! Recording chat changes for the audit trail (docs/audit-trail.md).
//!
//! With audit on, a send, edit or delete queues its record in its own transaction. It does
//! so only when the conversation rule says the conversation is recorded. With audit off,
//! nothing here runs and nothing is stored.

mod records;
mod rule;
mod tx;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use push_audit::AuditConfig;
use push_audit::record::{
    AuditRecord, Body, Member as RecordMember, Payload, RecordKind, Timestamp,
};
use uuid::Uuid;

pub(crate) use records::{changed, sent};
pub use tx::{
    AuditMember, AuditTx, OptOutChange, OutboxRow, RecordedMessage, RecordingState, decode_record,
    encode_record,
};

use crate::error::DomainResult;
use crate::ids::ConversationId;
use crate::model::{Entry, Member, SendReceipt};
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

/// Applies the rule to the current members at a send and keeps the conversation's recording
/// state. Becoming recorded makes the members list due on the next record queued. Returns
/// `None` when the send is not recorded.
async fn recording<'members, T: Tx>(
    tx: &mut T,
    members: &'members [Member],
    settings: &AuditSettings,
    receipt: &SendReceipt,
) -> DomainResult<Option<Recording<'members>>> {
    let current = current(members);
    let Some(conversation) = current.first().map(|row| row.conversation_id) else {
        return Ok(None);
    };
    let users: Vec<_> = current.iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    let recorded = rule::is_recorded(&settings.config, &states);
    let previous = tx.audit_recording(conversation).await?;
    if recorded != previous.is_some_and(|state| state.recorded) {
        let snapshot_due = recorded || previous.is_some_and(|state| state.snapshot_due);
        let state = RecordingState {
            recorded,
            snapshot_due,
        };
        tx.set_audit_recording(conversation, state, receipt.server_ts)
            .await?;
    }
    Ok(recorded.then_some(Recording {
        conversation,
        states,
        members,
    }))
}

/// The members list, when the conversation's next record is due to carry it. Clears the
/// flag, so only the first record queued carries it.
async fn take_snapshot<T: Tx>(
    tx: &mut T,
    recording: &Recording<'_>,
    at: DateTime<Utc>,
) -> DomainResult<Option<Vec<RecordMember>>> {
    let state = tx.audit_recording(recording.conversation).await?;
    let Some(state) = state.filter(|state| state.snapshot_due) else {
        return Ok(None);
    };
    let cleared = RecordingState {
        snapshot_due: false,
        ..state
    };
    tx.set_audit_recording(recording.conversation, cleared, at)
        .await?;
    let current = current(recording.members);
    let users: Vec<_> = current.iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    Ok(Some(rule::members_at_time(&current, &states)))
}
/// Queues the record of `entry`, the entry the change appended, with `payload`.
async fn queue<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: Recording<'_>,
    entry: &Entry,
    payload: Payload,
) -> DomainResult<()> {
    let members_at_time = take_snapshot(tx, &recording, entry.server_ts).await?;
    let mut actor = rule::actor(&recording.states, entry.sender_id);
    actor.device_id = entry.sender_device_id.map(|device| device.0);
    let record = AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: Timestamp(entry.server_ts),
        client_ts: entry.client_ts.map(Timestamp),
        actor,
        conversation_id: Some(entry.conversation_id.0),
        members_at_time,
        correlation: None,
        config_version: settings.version.clone(),
        policy_version: None,
        body: Body::Plain(payload),
    };
    tx.queue_audit_record(&record).await
}
