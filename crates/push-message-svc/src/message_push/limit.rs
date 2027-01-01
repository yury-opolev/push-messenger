//! At most one push for the messages of a conversation and a person in 30 seconds. The questions and
//! the ends of work of a session have limits of their own. For all replicas together.

use std::time::Duration;

use push_domain::{ConversationId, UserId};
use redis::aio::ConnectionManager;
use redis::{ErrorKind, RedisError, RedisResult};

use crate::web_push::names::pair_name;

/// After a push, later messages of the conversation send none for this long.
const WINDOW: Duration = Duration::from_secs(30);
/// After a push about an end of work, the session's next one sends none for this long.
const FINISHED_WINDOW: Duration = Duration::from_secs(5);
/// The ends of work of one session that make a push in an hour.
const MAX_FINISHED: u32 = 60;
/// The questions of one session that make a push in a minute and in an hour. Nobody answers more.
const MAX_QUESTIONS_IN_A_MINUTE: u32 = 10;
const MAX_QUESTIONS: u32 = 120;
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
/// How long Redis may take to answer.
const REDIS_TIMEOUT: Duration = Duration::from_secs(2);

/// The two are hashed, so the name does not say who gets messages in which conversation.
fn key(conversation: ConversationId, person: UserId) -> String {
    format!("push:message-cap:{}", pair_name(conversation.0, person.0))
}

/// The names of two counters of a session, hashed as above.
fn session_keys(names: [&str; 2], session: UserId, owner: UserId) -> [String; 2] {
    let pair = pair_name(session.0, owner.0);
    names.map(|name| format!("push:{name}:{pair}"))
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
        self.starts(&key(conversation, person), WINDOW).await
    }

    /// Whether `owner` may be told of one more end of work of `session`. If so, it counts.
    pub(super) async fn is_within_ends(&self, session: UserId, owner: UserId) -> RedisResult<bool> {
        let [window, hour] = session_keys(["finished-cap", "finished-hour"], session, owner);
        if !self.starts(&window, FINISHED_WINDOW).await? {
            return Ok(false);
        }
        self.counts_within(&hour, HOUR, MAX_FINISHED).await
    }

    /// Whether `owner` may be told of one more question of `session`. If so, it counts.
    pub(super) async fn is_within_questions(
        &self,
        session: UserId,
        owner: UserId,
    ) -> RedisResult<bool> {
        let names = ["question-minute", "question-hour"];
        let [minute, hour] = session_keys(names, session, owner);
        let max = MAX_QUESTIONS_IN_A_MINUTE;
        Ok(self.counts_within(&minute, MINUTE, max).await?
            && self.counts_within(&hour, HOUR, MAX_QUESTIONS).await?)
    }

    /// Counts one more in the `window` with this name, which starts with the first one. Whether that
    /// is within `max`.
    async fn counts_within(&self, name: &str, window: Duration, max: u32) -> RedisResult<bool> {
        let mut count = redis::pipe();
        count
            .atomic()
            .cmd("SET")
            .arg(name)
            .arg(0)
            .arg("NX")
            .arg("EX")
            .arg(window.as_secs())
            .ignore()
            .incr(name, 1);
        let count = &count;
        let counted = push_credentials::retry_if_dropped(|| async move {
            count.query_async::<(u32,)>(&mut self.0.clone()).await
        });
        let (count,) = in_time(counted).await?;
        Ok(count <= max)
    }

    /// Whether no `window` with this name runs. If so, one starts now.
    async fn starts(&self, name: &str, window: Duration) -> RedisResult<bool> {
        let mut command = redis::cmd("SET");
        command
            .arg(name)
            .arg(1)
            .arg("NX")
            .arg("EX")
            .arg(window.as_secs());
        // If the answer to the first try was lost, the second one says no: a push less, not one more.
        let command = &command;
        let set = push_credentials::retry_if_dropped(|| async move {
            command
                .query_async::<Option<String>>(&mut self.0.clone())
                .await
        });
        Ok(in_time(set).await?.is_some())
    }
}

async fn in_time<T>(answer: impl Future<Output = RedisResult<T>>) -> RedisResult<T> {
    tokio::time::timeout(REDIS_TIMEOUT, answer)
        .await
        .unwrap_or_else(|_| Err(RedisError::from((ErrorKind::Io, "no answer in time"))))
}
