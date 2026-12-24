//! Emoji reactions (docs/reactions.md): setting one, and reading those held.

use std::sync::atomic::Ordering;

use push_domain::{ConversationId, MessageId};
use push_proto::v1::{SetReaction, request, response};
use uuid::Uuid;

use super::Client;
use super::requests::unexpected;
use crate::SdkError;
use crate::reactions::{Reaction, Revised, not_available};
use crate::store::bytes;

impl Client {
    /// Sets the user's reaction to a message to `emoji`, exactly one emoji, in place of the one
    /// before; `None` removes it. Answers the reaction as it is now. Fails with
    /// `not_available` unless the app set [`Config::reactions`](crate::Config::reactions) and
    /// the serving connection offers them.
    pub async fn set_reaction(
        &self,
        conversation: ConversationId,
        message: MessageId,
        emoji: Option<&str>,
    ) -> Result<Reaction, SdkError> {
        if !self.inner.shared.reactions.load(Ordering::SeqCst) {
            return Err(not_available());
        }
        let body = request::Body::SetReaction(SetReaction {
            change_id: bytes(Uuid::now_v7()),
            conversation_id: bytes(conversation.0),
            message_id: bytes(message.0),
            emoji: emoji.unwrap_or_default().to_owned(),
        });
        let response::Body::Reaction(event) = self.request(body).await? else {
            return Err(unexpected());
        };
        self.inner.shared.learn_reaction(&event)?;
        Revised::from_event(&event)
            .map(|now| now.reaction)
            .ok_or_else(unexpected)
    }

    /// The current reactions to a message as this device knows them. They change with
    /// [`Event::ReactionChanged`](crate::Event::ReactionChanged).
    pub fn reactions(&self, message: MessageId) -> Result<Vec<Reaction>, SdkError> {
        self.inner.shared.store().reactions(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, MemorySecretStore};

    #[tokio::test]
    async fn without_an_offer_nothing_is_sent() {
        let config = Config::new("http://127.0.0.1:9", "ws://127.0.0.1:9", ":memory:");
        let secrets = std::sync::Arc::new(MemorySecretStore::default());
        let (client, _events) = Client::open(config, secrets).unwrap();
        let refused = client
            .set_reaction(ConversationId::new(), MessageId::new(), None)
            .await;
        assert_eq!(refused.unwrap_err().code(), "not_available");
        assert_eq!(client.reactions(MessageId::new()).unwrap(), []);
        client.close().await.unwrap();
    }
}
