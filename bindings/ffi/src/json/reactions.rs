//! Emoji reactions as JSON (docs/reactions.md).

use push_sdk::Reaction;
use serde_json::{Value, json};

/// `{"conversationId", "messageId", "userId", "emoji"}`; `emoji` is `null` once removed.
pub fn reaction(reaction: &Reaction) -> Value {
    json!({
        "conversationId": reaction.conversation_id.to_string(),
        "messageId": reaction.message_id.to_string(),
        "userId": reaction.user_id.to_string(),
        "emoji": reaction.emoji,
    })
}

/// The `reactionChanged` event.
pub fn reaction_changed(changed: &Reaction) -> Value {
    json!({"type": "reactionChanged", "reaction": reaction(changed)})
}

#[cfg(test)]
mod tests {
    use push_sdk::{ConversationId, Event, MessageId, UserId};

    use super::*;

    #[test]
    fn a_changed_reaction_names_the_message_and_the_person() {
        let mut changed = Reaction {
            conversation_id: ConversationId::new(),
            message_id: MessageId::new(),
            user_id: UserId::new(),
            emoji: Some("\u{1f44d}".to_owned()),
        };
        let value = super::super::event(&Event::ReactionChanged(changed.clone()));
        assert_eq!(value["type"], "reactionChanged");
        assert_eq!(value["reaction"]["emoji"], "\u{1f44d}");
        let user = changed.user_id.to_string();
        assert_eq!(value["reaction"]["userId"], user);
        changed.emoji = None;
        assert_eq!(reaction(&changed)["emoji"], Value::Null);
    }
}
