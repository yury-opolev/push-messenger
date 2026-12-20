use super::State;
use crate::UserId;
use crate::model::{ConversationFlags, ConversationKind};

pub(super) fn flags(state: &State, user: UserId) -> Vec<ConversationFlags> {
    state
        .members
        .keys()
        .filter(|(_, member)| *member == user)
        .filter_map(|(conversation, _)| {
            let found = state.conversations.get(conversation)?;
            let view = state.conversation_views.get(&(*conversation, user));
            let deleted = state
                .members
                .keys()
                .filter(|(id, peer)| {
                    found.kind == ConversationKind::Direct && id == conversation && *peer != user
                })
                .find_map(|(_, peer)| state.deleted_users.get(peer));
            let changed_at = match (view, deleted) {
                (None, None) => return None,
                (Some((_, at)), None) | (None, Some(at)) => *at,
                (Some((_, viewed)), Some(deleted)) => (*viewed).max(*deleted),
            };
            Some(ConversationFlags {
                conversation_id: *conversation,
                hidden: view.is_some_and(|(hidden, _)| *hidden),
                peer_deleted: deleted.is_some(),
                changed_at,
            })
        })
        .collect()
}
