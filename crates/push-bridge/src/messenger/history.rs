//! The texts others wrote in a conversation, read again from the server.

use push_sdk::{Client, ConversationId, Message, MessageKind, SdkError, UserId};

/// The newest messages of a conversation that are looked at: the largest history page.
const READ: u32 = 100;

/// [`super::Messenger::texts_since`]: those not written by `me`.
pub(super) async fn texts_since(
    client: &Client,
    me: UserId,
    conversation: ConversationId,
    seq: i64,
) -> Result<Vec<Message>, SdkError> {
    let mut messages = client.fetch_history(conversation, None, READ).await?;
    let oldest = messages.iter().filter_map(|message| message.seq).min();
    if messages.len() >= READ as usize && oldest.is_some_and(|oldest| oldest > seq) {
        tracing::warn!(event = "left_texts_cut", read = READ);
    }
    messages.retain(|message| {
        message.sender_id != me
            && message.kind == MessageKind::Text
            && !message.deleted
            && message.seq.is_some_and(|stored| stored >= seq)
    });
    Ok(messages)
}
