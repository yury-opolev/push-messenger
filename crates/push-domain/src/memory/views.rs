use super::State;
use crate::model::{ConversationFlags, ConversationKind, EntryKind};
use crate::{ConversationId, UserId};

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

impl State {
    /// The first live message after `after`, up to `up_to`.
    pub(super) fn first_live_message(
        &self,
        conversation: ConversationId,
        after: i64,
        up_to: i64,
        not_from: Option<UserId>,
    ) -> Option<i64> {
        if after >= up_to {
            return None;
        }
        self.entries
            .range((conversation, after + 1)..=(conversation, up_to))
            .map(|(_, entry)| entry)
            .find(|entry| {
                entry.kind == EntryKind::Message
                    && entry.deleted_at.is_none()
                    && not_from.is_none_or(|user| entry.sender_id != user)
            })
            .map(|entry| entry.seq)
    }
}
