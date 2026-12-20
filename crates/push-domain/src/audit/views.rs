//! Records of a member hiding a conversation or seeing it again.

use push_audit::record::system::ConversationHidden;
use push_audit::record::{Payload, RecordKind};

use super::system::{Moment, queue_in};
use super::{Draft, actor_of, evaluate, recorded_among, rule};
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::store::Tx;

/// A change of one member's view of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewChange {
    user: UserId,
    conversation: ConversationId,
    hidden: bool,
    /// The server changed the view, such as a new message showing the conversation again.
    automatic: bool,
}

impl ViewChange {
    /// `user` hid the conversation, or showed it again.
    pub(crate) fn by(user: UserId, conversation: ConversationId, hidden: bool) -> Self {
        Self {
            user,
            conversation,
            hidden,
            automatic: false,
        }
    }

    /// The server hid the conversation from `user`, or showed it again.
    pub(crate) fn automatic(user: UserId, conversation: ConversationId, hidden: bool) -> Self {
        Self {
            automatic: true,
            ..Self::by(user, conversation, hidden)
        }
    }
}

/// Queues a change of a member's view, when the rule records the conversation now.
///
/// A member's own change comes under the conversation lock ([`super::lock_conversation`]).
/// An automatic change may come outside it, while an account is deleted. So it only reads
/// the rule, and leaves the recording state and the members list to the conversation's own
/// changes.
pub(crate) async fn hidden<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    change: ViewChange,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::ConversationHidden) else {
        return Ok(());
    };
    let members = tx.members(change.conversation).await?;
    let payload = Payload::ConversationHidden(ConversationHidden {
        hidden: change.hidden,
        automatic: change.automatic,
    });
    if change.automatic {
        if !recorded_among(tx, settings, &members).await? {
            return Ok(());
        }
        let mut draft = Draft::new(actor_of(tx, change.user).await?, at.now, payload);
        draft.conversation = Some(change.conversation);
        return tx.queue_audit_record(&draft.build(settings)).await;
    }
    let evaluation = evaluate(tx, settings, change.conversation, &members, at.now).await?;
    if !evaluation.recorded {
        return Ok(());
    }
    let actor = rule::actor(&evaluation.recording.states, change.user);
    let draft = Draft::new(actor, at.now, payload);
    queue_in(tx, settings, &evaluation.recording, draft).await
}
