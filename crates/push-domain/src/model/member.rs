use super::Role;
use crate::ids::{ConversationId, UserId};

/// One user's membership of a conversation, current or former.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub conversation_id: ConversationId,
    pub user_id: UserId,
    pub role: Role,
    /// First `seq` this member may see.
    pub visible_from_seq: i64,
    /// Last `seq` visible after leaving; `None` while a current member.
    pub left_at_seq: Option<i64>,
    pub read_seq: i64,
    /// The group's title when this member left; `None` while a current member, in a direct
    /// conversation, and when a version before 0.1.19 recorded the leave.
    pub left_title: Option<String>,
}

impl Member {
    pub fn is_current(&self) -> bool {
        self.left_at_seq.is_none()
    }

    /// Highest `seq` this member may see, given the conversation's `last_seq`.
    pub fn visible_upper(&self, last_seq: i64) -> i64 {
        self.left_at_seq.unwrap_or(last_seq)
    }
}
