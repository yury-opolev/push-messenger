//! Telling members that a conversation started or stopped being recorded (A6).
//!
//! The stored recording state changes with the rule's answer at a send, a membership
//! change or an opt-out (C11). Each change appends an `AuditRecording` system entry,
//! queues a `recording.changed` record and gives every current member the new flags.

use chrono::{DateTime, Utc};
use push_audit::record::trail::RecordingChanged;
use push_audit::record::{Actor, Payload};
use push_audit::{AuditConfig, Label};
use uuid::Uuid;

use super::disclosure::{self, AuditDisclosure, AuditReason};
use super::system::queue_in;
use super::{AuditSettings, Draft, Evaluation, Recording, actor_of, members_list};
use crate::error::{DomainError, DomainResult};
use crate::groups::system_entry;
use crate::ids::{ConversationId, UserId};
use crate::notify::Event;
use crate::store::Tx;
use crate::system::SystemEvent;

/// Tells the members when `evaluation` changed the conversation's recording state: the
/// system entry, its record, and the events to publish after the commit. Those wake every
/// current member's devices for the entry and give each the new flags. `cause` is
/// the member whose change caused it; `None` when the settings did. The caller holds the
/// conversation lock.
pub(super) async fn announce<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    evaluation: &Evaluation<'_>,
    cause: Option<UserId>,
    at: DateTime<Utc>,
) -> DomainResult<Vec<Event>> {
    if !evaluation.changed {
        return Ok(Vec::new());
    }
    let config = settings.config();
    let recording = &evaluation.recording;
    let event = append_notice(tx, config, evaluation, (cause, at)).await?;
    record(tx, settings, recording, (cause, at), &event).await?;
    let everyone: Vec<UserId> = recording.states.iter().map(|state| state.user).collect();
    let mut events = vec![Event::EntriesAvailable {
        users: everyone.clone(),
    }];
    events.extend(flags(tx, config, recording, &everyone).await?);
    Ok(events)
}

/// Tells `joined`, who just joined a recorded group, that it is recorded. Their log starts
/// at the entry that added them, so the change appends an `AuditRecording` entry after it,
/// for every client, and gives them the flags. Their consent cannot come first: an admin
/// adds them. Returns the events to publish after the commit.
pub(super) async fn joined_recorded<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    evaluation: &Evaluation<'_>,
    (cause, at): (Option<UserId>, DateTime<Utc>),
    joined: &[UserId],
) -> DomainResult<Vec<Event>> {
    let config = settings.config();
    append_notice(tx, config, evaluation, (cause, at)).await?;
    let recording = &evaluation.recording;
    let users = recording.states.iter().map(|state| state.user).collect();
    let mut events = vec![Event::EntriesAvailable { users }];
    events.extend(flags(tx, config, recording, joined).await?);
    Ok(events)
}

/// Appends the `AuditRecording` entry of the conversation's state that `cause` caused at
/// `at`, and returns its event.
async fn append_notice<T: Tx>(
    tx: &mut T,
    config: &AuditConfig,
    evaluation: &Evaluation<'_>,
    (cause, at): (Option<UserId>, DateTime<Utc>),
) -> DomainResult<SystemEvent> {
    let recording = &evaluation.recording;
    let recorded = evaluation.recorded;
    let event = SystemEvent::AuditRecording {
        actor: cause.unwrap_or(UserId(Uuid::nil())),
        recorded,
        retention_days: disclosure::retention_days(config),
        reason: disclosure::reason(config, &recording.states, recorded),
    };
    let seq = tx.next_seq(recording.conversation, at).await?;
    tx.insert_entry(system_entry(recording.conversation, seq, &event, at))
        .await?;
    Ok(event)
}

/// Queues the `recording.changed` record of `event`, an `AuditRecording` entry that
/// `cause` caused at `at`. It always lists the members, and leaves a members list that is
/// due to the next record of the conversation's own changes.
async fn record<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    (cause, at): (Option<UserId>, DateTime<Utc>),
    event: &SystemEvent,
) -> DomainResult<()> {
    let SystemEvent::AuditRecording {
        recorded,
        retention_days,
        reason,
        ..
    } = *event
    else {
        return Ok(());
    };
    let actor = match cause {
        Some(user) => actor_of(tx, user).await?,
        None => Actor::service(),
    };
    let payload = Payload::RecordingChanged(RecordingChanged {
        recorded,
        reason: label(reason)?,
        retention_days,
    });
    let mut draft = Draft::new(actor, at, payload);
    draft.members_at_time = Some(members_list(tx, recording).await?);
    queue_in(tx, settings, recording, draft).await
}

fn label(reason: AuditReason) -> DomainResult<Label> {
    Label::parse(reason.as_str())
        .map_err(|_| DomainError::Store("an audit reason is not a label".into()))
}

/// The flags events that tell each of `to` the conversation's audit state, with their
/// other flags as stored.
pub(super) async fn flags<T: Tx>(
    tx: &mut T,
    config: &AuditConfig,
    recording: &Recording<'_>,
    to: &[UserId],
) -> DomainResult<Vec<Event>> {
    let states = &recording.states;
    let disclose = |user| disclosure::disclose(config, states, user);
    flags_of(tx, recording.conversation, to, disclose).await
}

/// The flags events that tell each of `to` the disclosure `audit` gives them, with their
/// other flags as stored, read in one go.
pub(super) async fn flags_of<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    to: &[UserId],
    audit: impl Fn(UserId) -> AuditDisclosure,
) -> DomainResult<Vec<Event>> {
    let views = tx.audit_member_views(conversation).await?;
    Ok(to
        .iter()
        .map(|&user| {
            let own = views.iter().find(|view| view.user == user);
            Event::AuditFlags {
                user,
                conversation,
                hidden: own.is_some_and(|view| view.hidden),
                peer_deleted: own.is_some_and(|view| view.peer_deleted),
                audit: audit(user),
            }
        })
        .collect())
}
