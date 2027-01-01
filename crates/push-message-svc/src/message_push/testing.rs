//! What the tests of messages and of calls share.

use push_domain::{
    ContentType, ConversationId, InMemoryStore, NewMessage, PushKinds, SessionKinds, UserId,
};

use super::MessagePush;
use crate::notify::RedisNotifier;
use crate::web_push::endpoint::{PushService, Services};
use crate::web_push::send::PushClient;
use crate::web_push::testing::world::Ground;

/// The switches of a device that wants messages only.
pub(crate) const MESSAGES: PushKinds = PushKinds {
    calls: false,
    missed_calls: false,
    messages: true,
    sessions: SessionKinds::UNCHOSEN,
};

/// Pushes to the devices on `ground`, with the limit in the Redis at `url`.
pub(crate) async fn push_on(ground: &Ground, url: &str) -> MessagePush<InMemoryStore> {
    MessagePush::new(
        ground.store.clone(),
        &RedisNotifier::connect(url).await.unwrap(),
        PushClient::for_tests(&ground.server),
        Services::new([PushService::Google]),
        ground.metrics.clone(),
    )
}

/// A message in a new conversation.
pub(crate) fn new_message(from: UserId, to: UserId) -> NewMessage {
    NewMessage {
        conversation: ConversationId::new(),
        sender: from,
        recipients: vec![to],
        content_type: ContentType::Text,
        asks: false,
        sent_at: chrono::Utc::now(),
    }
}
