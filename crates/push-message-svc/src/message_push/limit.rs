//! At most one push for a conversation and a person in 30 seconds, for all replicas together.

use std::time::Duration;

use push_domain::{ConversationId, UserId};
use redis::aio::ConnectionManager;
use redis::{ErrorKind, RedisError, RedisResult};

use crate::web_push::names::pair_name;

/// After a push, later messages of the conversation send none for this long.
const WINDOW: Duration = Duration::from_secs(30);
/// How long Redis may take to answer.
const REDIS_TIMEOUT: Duration = Duration::from_secs(2);

/// The two are hashed, so the name does not say who gets messages in which conversation.
fn key(conversation: ConversationId, person: UserId) -> String {
    format!("push:message-cap:{}", pair_name(conversation.0, person.0))
}

pub(super) struct Limit(ConnectionManager);

impl Limit {
    pub(super) fn new(connection: ConnectionManager) -> Self {
        Self(connection)
    }

    /// Whether `person` got no push for `conversation` in the last 30 seconds. If so, they
    /// count as told from now on.
    pub(super) async fn is_first(
        &self,
        conversation: ConversationId,
        person: UserId,
    ) -> RedisResult<bool> {
        let mut command = redis::cmd("SET");
        command
            .arg(key(conversation, person))
            .arg(1)
            .arg("NX")
            .arg("EX")
            .arg(WINDOW.as_secs());
        // If the answer to the first try was lost, the second one says no: a push less, not one more.
        let command = &command;
        let set = push_credentials::retry_if_dropped(|| async move {
            command
                .query_async::<Option<String>>(&mut self.0.clone())
                .await
        });
        match tokio::time::timeout(REDIS_TIMEOUT, set).await {
            Ok(answer) => Ok(answer?.is_some()),
            Err(_) => Err(RedisError::from((ErrorKind::Io, "no answer in time"))),
        }
    }
}
