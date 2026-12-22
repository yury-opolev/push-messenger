//! The texts of a conversation, read again from the server.

use push_sdk::{Client, ConversationId, Message, MessageKind, SdkError};

/// The first and the last `seq` of a part of a conversation.
pub type Range = (i64, i64);

/// The largest history page.
const PAGE: i64 = 100;

/// [`super::Messenger::texts_in`]: from the newest page of the range.
pub(super) async fn texts_in(
    client: &Client,
    conversation: ConversationId,
    (first, last): Range,
) -> Result<Vec<Message>, SdkError> {
    let count = last.saturating_sub(first).saturating_add(1);
    if count > PAGE {
        tracing::warn!(event = "left_texts_cut", count);
    }
    let limit = u32::try_from(count.clamp(1, PAGE)).unwrap_or(1);
    let before = Some(last.saturating_add(1));
    let mut messages = client.fetch_history(conversation, before, limit).await?;
    messages.retain(|message| {
        message.kind == MessageKind::Text && message.seq.is_some_and(|seq| seq >= first)
    });
    Ok(messages)
}
