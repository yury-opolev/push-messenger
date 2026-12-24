//! Emoji reactions (docs/reactions.md) as the app sees them.

use push_domain::{ConversationId, MessageId, UserId};
use push_proto::v1::ReactionEvent;
use uuid::Uuid;

use crate::SdkError;

/// One person's reaction to a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub conversation_id: ConversationId,
    pub message_id: MessageId,
    pub user_id: UserId,
    /// The emoji; `None` once removed.
    pub emoji: Option<String>,
}

/// A reaction with its rev, which orders the changes of a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Revised {
    pub reaction: Reaction,
    pub rev: i64,
}

impl Revised {
    /// `None` when an id is not an id.
    pub fn from_event(event: &ReactionEvent) -> Option<Self> {
        Some(Self {
            reaction: Reaction {
                conversation_id: ConversationId(Uuid::from_slice(&event.conversation_id).ok()?),
                message_id: MessageId(Uuid::from_slice(&event.message_id).ok()?),
                user_id: UserId(Uuid::from_slice(&event.user_id).ok()?),
                emoji: Some(event.emoji.clone()).filter(|emoji| !emoji.is_empty()),
            },
            rev: event.rev,
        })
    }
}

/// The error of a reaction on a connection without them: the app did not ask for them
/// ([`crate::Config::reactions`]), or the server does not offer them.
pub(crate) fn not_available() -> SdkError {
    SdkError::Server {
        code: "not_available".to_owned(),
        message: "reactions are not available on this connection".to_owned(),
        retryable: false,
        retry_after_s: None,
        action_id: None,
    }
}
