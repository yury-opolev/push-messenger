//! Records of conversations: creation, renames and membership changes.
//!
//! A membership change is recorded when the rule records the members before it or after
//! it, with the opt-outs that count at that moment. So the trail shows the change that
//! starts recording and the one that stops it. The caller holds the conversation lock.
//!
//! The members are told when the change starts or stops recording, and a member who
//! joins a recorded group is told that it is recorded.

use chrono::{DateTime, Utc};
use push_audit::Content;
use push_audit::record::system::{
    ConversationCreated, ConversationKind, ConversationRenamed, MembershipChange, MembershipChanged,
};
use push_audit::record::{Payload, RecordKind};
use uuid::Uuid;

use super::system::{Moment, queue_in};
use super::transition::{announce, flags};
use super::{
    AuditSettings, Draft, Evaluation, RecordingState, actor_of, current, evaluate, members_list,
    recorded_among, rule, take_due,
};
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::Member;
use crate::notify::Event;
use crate::store::Tx;
use crate::system::SystemEvent;

/// Queues the creation of the direct conversation that `creator` opened. A recorded one
/// starts with its `AuditRecording` entry. Nobody is notified: the creator learns of it
/// in the answer, and the other member with the first message, as without audit.
pub(crate) async fn conversation_created<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    conversation: ConversationId,
    creator: UserId,
) -> DomainResult<()> {
    let Some(settings) = at.audit else {
        return Ok(());
    };
    let members = tx.members(conversation).await?;
    let evaluation = evaluate(tx, settings, conversation, &members, at.now).await?;
    let payload = Payload::ConversationCreated(ConversationCreated {
        conversation_kind: ConversationKind::Direct,
        title: None,
    });
    let draft = Draft::new(actor_of(tx, creator).await?, at.now, payload);
    queue_change(tx, settings, (&evaluation, false), draft).await?;
    announce(tx, settings, &evaluation, Some(creator), at.now).await?;
    Ok(())
}

/// Queues the records of a group change: the system entries it appended, in order.
/// `before` holds the member rows before the change. A membership record always lists the
/// members after the change. Returns the flags events to publish after the commit.
pub(crate) async fn group_changed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    conversation: ConversationId,
    before: &[Member],
    events: &[SystemEvent],
) -> DomainResult<Vec<Event>> {
    let Some(settings) = at.audit else {
        return Ok(Vec::new());
    };
    let recorded_before = recorded_among(tx, settings, before).await?;
    let members = tx.members(conversation).await?;
    let evaluation = evaluate(tx, settings, conversation, &members, at.now).await?;
    for event in events {
        let Some(payload) = group_payload(settings.config().content, event) else {
            continue;
        };
        let draft = Draft::new(actor_of(tx, event.actor()).await?, at.now, payload);
        queue_change(tx, settings, (&evaluation, recorded_before), draft).await?;
    }
    let cause = events.last().map(SystemEvent::actor);
    if evaluation.changed {
        return announce(tx, settings, &evaluation, cause, at.now).await;
    }
    let joined = joined(before, &members);
    if !evaluation.recorded || joined.is_empty() {
        return Ok(Vec::new());
    }
    flags(tx, settings.config(), &evaluation.recording, &joined).await
}

/// The current members after a change who were not current members before it.
fn joined(before: &[Member], after: &[Member]) -> Vec<UserId> {
    let before: Vec<UserId> = current(before).iter().map(|row| row.user_id).collect();
    current(after)
        .iter()
        .map(|row| row.user_id)
        .filter(|user| !before.contains(user))
        .collect()
}

/// Queues `draft` as the rule says. A membership change that `include` leaves out makes
/// the members list due on the next record, so that record shows who is there.
async fn queue_change<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    (evaluation, recorded_before): (&Evaluation<'_>, bool),
    mut draft: Draft,
) -> DomainResult<()> {
    let kind = draft.payload.kind();
    let membership = kind == RecordKind::MembershipChanged;
    let conversation = evaluation.recording.conversation;
    if !(evaluation.recorded || membership && recorded_before) {
        return Ok(());
    }
    if !settings.includes(kind) {
        if membership && evaluation.recorded {
            mark_due(tx, conversation, draft.at).await?;
        }
        return Ok(());
    }
    if membership {
        take_due(tx, conversation, draft.at).await?;
        draft.members_at_time = Some(members_list(tx, &evaluation.recording).await?);
    }
    queue_in(tx, settings, &evaluation.recording, draft).await
}

/// Makes the members list due on the conversation's next record, while it is recorded.
async fn mark_due<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    at: DateTime<Utc>,
) -> DomainResult<()> {
    let state = tx.audit_recording(conversation).await?;
    let Some(state) = state.filter(|state| state.recorded && !state.snapshot_due) else {
        return Ok(());
    };
    let due = RecordingState {
        snapshot_due: true,
        ..state
    };
    tx.set_audit_recording(conversation, due, at).await
}

/// The payload that records a group's system entry. Titles are left out with
/// `content: metadata`, as bodies are. `None` for an `AuditRecording` entry, which has
/// a record of its own.
fn group_payload(content: Content, event: &SystemEvent) -> Option<Payload> {
    let title = |title: &String| (content == Content::Full).then(|| title.clone());
    Some(match event {
        SystemEvent::Created { title: named, .. } => {
            Payload::ConversationCreated(ConversationCreated {
                conversation_kind: ConversationKind::Group,
                title: title(named),
            })
        }
        SystemEvent::Renamed { title: named, .. } => {
            Payload::ConversationRenamed(ConversationRenamed {
                title: title(named),
            })
        }
        SystemEvent::MembersAdded { users, .. } => membership(
            MembershipChange::Added,
            users.iter().map(|user| user.0),
            None,
        ),
        SystemEvent::MemberRemoved { user, .. } => {
            membership(MembershipChange::Removed, [user.0], None)
        }
        SystemEvent::MemberLeft { actor } => membership(MembershipChange::Left, [actor.0], None),
        SystemEvent::RoleChanged { user, role, .. } => {
            membership(MembershipChange::RoleChanged, [user.0], Some(*role))
        }
        SystemEvent::AdminPromoted { user, .. } => membership(
            MembershipChange::RoleChanged,
            [user.0],
            Some(crate::model::Role::Admin),
        ),
        SystemEvent::AuditRecording { .. } => return None,
    })
}

fn membership(
    change: MembershipChange,
    members: impl IntoIterator<Item = Uuid>,
    role: Option<crate::model::Role>,
) -> Payload {
    Payload::MembershipChanged(MembershipChanged {
        change,
        members: members.into_iter().collect(),
        role: role.map(|role| rule::role_name(role).to_string()),
    })
}
