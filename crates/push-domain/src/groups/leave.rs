use super::begin_change;
use crate::audit::{self, Moment, ViewChange};
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::model::Role;
use crate::notify::Event;
use crate::store::Tx;
use crate::system::SystemEvent;

/// The usual self-leave entry and admin succession, also used for deleted agents.
/// Each group commits separately, so retries only touch memberships still current.
pub(crate) async fn leave_on<T: Tx>(
    tx: &mut T,
    user: UserId,
    conversation: ConversationId,
    at: Moment<'_>,
    hide_singleton: bool,
) -> DomainResult<Vec<Event>> {
    let mut change = begin_change(tx, conversation, at).await?;
    let mut leaver = change.member(user).cloned().ok_or(DomainError::NotMember)?;
    if !leaver.is_current() {
        return Ok(Vec::new());
    }
    leaver.left_at_seq = Some(
        change
            .append(&SystemEvent::MemberLeft { actor: user })
            .await?,
    );
    leaver.left_title = change.conversation.title.clone();
    change.put_member(leaver).await?;
    if let Some(mut heir) = change.heir() {
        change
            .append(&SystemEvent::AdminPromoted {
                actor: user,
                user: heir.user_id,
            })
            .await?;
        heir.role = Role::Admin;
        change.put_member(heir).await?;
    }
    let mut events = Vec::new();
    if hide_singleton && change.current_count() == 1 {
        let remaining = change
            .members
            .iter()
            .find(|member| member.is_current())
            .unwrap();
        let user = remaining.user_id;
        if change
            .tx
            .set_conversation_hidden(conversation, user, true, at.now)
            .await?
        {
            let view = ViewChange::automatic(user, conversation, true).under_lock();
            let told = audit::hidden(&mut *change.tx, at, view).await?;
            events.push(Event::ConversationFlags {
                user,
                conversation,
                hidden: true,
                peer_deleted: false,
            });
            events.extend(told);
        }
    }
    events.extend(change.finish(Some(user)).await?);
    Ok(events)
}
