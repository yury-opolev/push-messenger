//! What kind of conversation a text is in. A delivery comes before the listing that names
//! the conversation's kind, so a stored conversation may be of an unknown kind: that is
//! never a "no".

use push_sdk::{Client, Conversation, ConversationId, ConversationKind, SdkError, UserId};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// When the last listing was answered. Whoever asked before that shares its answer.
#[derive(Default)]
pub(super) struct Listing(Mutex<Option<Instant>>);

impl Listing {
    /// Lists the conversations, unless a listing was answered since the call: one listing
    /// serves all chats that wait.
    async fn refresh(&self, client: &Client) -> Result<(), SdkError> {
        let asked = Instant::now();
        let mut answered = self.0.lock().await;
        if answered.is_none_or(|at| at < asked) {
            client.list_conversations().await?;
            *answered = Some(Instant::now());
        }
        Ok(())
    }

    /// [`super::Messenger::is_direct`]: what is stored when that says it, else what the
    /// server lists.
    pub(super) async fn is_direct(
        &self,
        client: &Client,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        if let Some(direct) = direct_with(client.conversation(conversation)?, peer) {
            return Ok(Some(direct));
        }
        self.refresh(client).await?;
        Ok(direct_with(client.conversation(conversation)?, peer))
    }
}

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
