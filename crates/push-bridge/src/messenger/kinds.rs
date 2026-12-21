//! What kind of conversation a text is in. A delivery comes before the listing that names
//! the conversation's kind, so a stored conversation may be of an unknown kind: that is
//! never a "no".

use push_sdk::{
    Client, Conversation, ConversationId, ConversationKind, Event, MessageKind, SdkError, UserId,
};

use super::TestMessenger;

/// The messages of one unplaced conversation that are read at the start.
const UNPLACED_READ: u32 = 100;

/// Whether `known` is the direct conversation with `peer`; `None` while its kind (or the
/// other member) is not known.
fn direct_with(known: Option<Conversation>, peer: UserId) -> Option<bool> {
    let known = known?;
    match known.kind {
        ConversationKind::Direct => known.peer.map(|member| member == peer),
        ConversationKind::Group => Some(false),
        ConversationKind::Unknown => None,
    }
}

/// [`super::Messenger::is_direct`] over the client: what is stored when that says it, else
/// what the server lists.
pub(super) async fn is_direct(
    client: &Client,
    conversation: ConversationId,
    peer: UserId,
) -> Result<Option<bool>, SdkError> {
    if let Some(direct) = direct_with(client.conversation(conversation)?, peer) {
        return Ok(Some(direct));
    }
    client.list_conversations().await?;
    Ok(direct_with(client.conversation(conversation)?, peer))
}

/// The texts that an earlier run of the bridge stored and never handled: it ended before
/// their conversation's kind was known. Read before the client connects, because its
/// first listing names the kinds.
pub fn unplaced_texts(client: &Client) -> Vec<Event> {
    stored_unplaced(client).unwrap_or_else(|error| {
        tracing::warn!(event = "unplaced_texts_failed", code = error.code());
        Vec::new()
    })
}

fn stored_unplaced(client: &Client) -> Result<Vec<Event>, SdkError> {
    let Some(me) = client.account()?.map(|account| account.user_id) else {
        return Ok(Vec::new());
    };
    let mut texts = Vec::new();
    for conversation in client.conversations_with(true)? {
        if conversation.kind != ConversationKind::Unknown {
            continue;
        }
        let messages = client.messages(conversation.id, None, UNPLACED_READ)?;
        // The agent wrote there already: nothing is handled twice.
        if messages.iter().any(|message| message.sender_id == me) {
            continue;
        }
        let unread = messages
            .into_iter()
            .filter(|message| message.kind == MessageKind::Text);
        texts.extend(unread.map(Event::MessageAdded));
    }
    if !texts.is_empty() {
        tracing::info!(event = "unplaced_texts_found", count = texts.len());
    }
    Ok(texts)
}

impl TestMessenger {
    /// The next question for a conversation's kind gets `answer`; without one, the kind
    /// is known.
    pub fn next_kind(&self, answer: Result<Option<bool>, SdkError>) {
        self.lock().kinds.push_back(answer);
    }

    pub(super) fn scripted_kind(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        let mut recorded = self.lock();
        let known = recorded.conversations.get(&peer) == Some(&conversation);
        recorded.kinds.pop_front().unwrap_or(Ok(Some(known)))
    }
}
