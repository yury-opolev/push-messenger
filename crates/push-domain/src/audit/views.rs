//! Records of a member hiding a conversation or seeing it again.

use push_audit::record::system::ConversationHidden;
use push_audit::record::{Payload, RecordKind};

use super::system::{Moment, queue_in};
use super::transition::announce;
use super::{Draft, actor_of, evaluate, members_now, recorded_among, rule};
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::notify::Event;
use crate::store::Tx;

/// A change of one member's view of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewChange {
    user: UserId,
    conversation: ConversationId,
    hidden: bool,
    /// The server changed the view, such as a new message showing the conversation again.
    automatic: bool,
    /// The caller holds the conversation lock.
    locked: bool,
}

impl ViewChange {
    /// `user` hid the conversation, or showed it again, under the conversation lock.
    pub(crate) fn by(user: UserId, conversation: ConversationId, hidden: bool) -> Self {
        Self {
            user,
            conversation,
            hidden,
            automatic: false,
            locked: true,
        }
    }

    /// The server hid the conversation from `user`, or showed it again, without the
    /// conversation lock.
    pub(crate) fn automatic(user: UserId, conversation: ConversationId, hidden: bool) -> Self {
        Self {
            automatic: true,
            locked: false,
            ..Self::by(user, conversation, hidden)
        }
    }

    /// The same change, made while the caller holds the conversation lock.
    pub(crate) fn under_lock(self) -> Self {
        Self {
            locked: true,
            ..self
        }
    }
}

/// Queues a change of a member's view, when the rule records the conversation now.
///
/// Under the conversation lock, the change keeps the recording state and takes the members
/// list when it is due. A change while an account is deleted comes without that lock: the
/// deleted user's lock is held, and appends take the conversation lock first. So it only
/// reads the rule and the state. It lists the members when the list is due, or when the
/// conversation has no state yet, but leaves the list due for the next record.
///
/// Under the lock, a change that finds that recording started or stopped tells the
/// members: the events to publish after the commit.
pub(crate) async fn hidden<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    change: ViewChange,
) -> DomainResult<Vec<Event>> {
    let Some(settings) = at.recording(RecordKind::ConversationHidden) else {
        return Ok(Vec::new());
    };
    let members = tx.members(change.conversation).await?;
    let payload = Payload::ConversationHidden(ConversationHidden {
        hidden: change.hidden,
        automatic: change.automatic,
    });
    if !change.locked {
        if !recorded_among(tx, settings, &members).await? {
            return Ok(Vec::new());
        }
        let mut draft = Draft::new(actor_of(tx, change.user).await?, at.now, payload);
        draft.conversation = Some(change.conversation);
        if list_due(tx, change.conversation).await? {
            draft.members_at_time = Some(members_now(tx, &members).await?);
        }
        super::enqueue(tx, settings, &draft.build(settings)).await?;
        return Ok(Vec::new());
    }
    let evaluation = evaluate(tx, settings, change.conversation, &members, at.now).await?;
    if evaluation.recorded {
        let actor = rule::actor(&evaluation.recording.states, change.user);
        let draft = Draft::new(actor, at.now, payload);
        queue_in(tx, settings, &evaluation.recording, draft).await?;
    }
    let cause = (!change.automatic).then_some(change.user);
    announce(tx, settings, &evaluation, cause, at.now).await
}

/// Whether the conversation's next record is due to list the members: it is flagged, or
/// the conversation is stored as not recorded, or has no state. Reads only. A conversation that
/// the first evaluation stored as unrecorded was never listed.
async fn list_due<T: Tx>(tx: &mut T, conversation: ConversationId) -> DomainResult<bool> {
    let state = tx.audit_recording(conversation).await?;
    Ok(state.is_none_or(|state| state.snapshot_due || !state.recorded))
}
