//! Web pushes about new messages, for people whose app is closed.
//!
//! **Who gets one.** Every subscribed device that wants messages, of every other current member of
//! the conversation. It also goes to a connected device: the server cannot know whether its page is
//! frozen. Agents get none, and an answer to a card makes none.
//!
//! **How many.** One for a conversation and a person in 30 seconds, see [`limit`].
//!
//! **Sending never waits for this.** [`MessagePush::stored`] only takes a place in a queue, and the
//! rest runs in the background. If Redis, the database or the push service fails, or if the queue
//! is full, there is no push, and the message is stored all the same. The queue and the requests
//! are apart from those of calls, so a flood of messages holds up no call.
//!
//! Nothing here logs a person, a device, a conversation or an address.

mod limit;
mod notice;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::TimeDelta;
use futures_util::future::join_all;
use push_domain::{ContentType, DomainResult, NewMessage, PushKind, Store, Tx, UserId};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use self::limit::Limit;
use self::notice::NoticeId;
use crate::metrics::Metrics;
use crate::notify::RedisNotifier;
use crate::web_push::counters::About;
use crate::web_push::courier::{Courier, HAND_OVER, Letter, not_noted};
use crate::web_push::crew::Queue;
use crate::web_push::endpoint::Services;
use crate::web_push::send::{PushClient, Urgency};
use crate::web_push::target::Target;
use crate::web_push::who::who;

/// Messages whose pushes are waiting or on their way.
pub(crate) const MAX_MESSAGES: usize = 256;
/// People whose subscriptions are read at a time. A big group must leave database connections for
/// the requests of others.
const MAX_LOOKUPS: usize = 2;
/// How long a push service keeps the push for a device that is switched off.
const LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// Hears of each stored message. It hides which store is behind it.
#[async_trait]
pub(crate) trait MessageListener: Send + Sync {
    /// Returns at once.
    fn stored(&self, message: NewMessage);
    /// Lets the work under way finish, for a few seconds at most.
    async fn drain(&self);
}

/// Web pushes about new messages.
pub(crate) struct MessagePush<S> {
    sender: Arc<Sender<S>>,
    queue: Queue,
}

struct Sender<S> {
    courier: Courier<S>,
    limit: Limit,
    lookups: Semaphore,
}

impl<S: Store + 'static> MessagePush<S> {
    /// Reads the subscriptions from `store`, keeps the limit in the Redis of `redis`, and sends
    /// with `client` to those of `services` only.
    pub(crate) fn new(
        store: S,
        redis: &RedisNotifier,
        client: PushClient,
        services: Services,
        metrics: Arc<Metrics>,
    ) -> Self {
        let sender = Sender {
            courier: Courier::new(About::Messages, store, client, services, metrics),
            limit: Limit::new(redis.connection()),
            lookups: Semaphore::new(MAX_LOOKUPS),
        };
        Self {
            sender: Arc::new(sender),
            queue: Queue::new(MAX_MESSAGES),
        }
    }
}

#[async_trait]
impl<S: Store + 'static> MessageListener for MessagePush<S> {
    fn stored(&self, message: NewMessage) {
        if message.content_type == ContentType::Answer || message.recipients.is_empty() {
            return;
        }
        let Some(place) = self.sender.courier.place(&self.queue) else {
            return;
        };
        let (sender, started) = (Arc::clone(&self.sender), Instant::now());
        self.sender.courier.crew.spawn(place, async move {
            let people = message.recipients.iter();
            join_all(people.map(|person| sender.tell_person(*person, &message, started))).await;
        });
    }

    async fn drain(&self) {
        self.sender.courier.crew.drain().await;
    }
}

impl<S: Store> Sender<S> {
    async fn tell_person(&self, person: UserId, message: &NewMessage, started: Instant) {
        let targets = self.targets(person, message);
        let Ok(targets) = tokio::time::timeout_at(started + HAND_OVER, targets).await else {
            tracing::warn!("the web push subscriptions could not be read in time");
            return;
        };
        let all = targets.iter();
        join_all(all.map(|target| self.tell(target, message, started))).await;
    }

    /// The devices of `person` to tell of `message` now.
    async fn targets(&self, person: UserId, message: &NewMessage) -> Vec<Target> {
        let targets = self.wanting(person, message).await;
        if targets.is_empty() || self.is_first(person, message).await {
            targets
        } else {
            Vec::new()
        }
    }

    /// The devices of `person` that want messages. For nearly everybody without one, this is a
    /// single read.
    async fn wanting(&self, person: UserId, message: &NewMessage) -> Vec<Target> {
        let _turn = self.lookups.acquire().await;
        let (kind, now) = (PushKind::Message, message.sent_at);
        let targets = self.courier.targets(person, kind, now).await;
        if targets.is_empty() || !self.is_agent(person).await {
            targets
        } else {
            Vec::new()
        }
    }

    /// Whether `person` is an agent, or cannot be read.
    async fn is_agent(&self, person: UserId) -> bool {
        self.read_is_agent(person).await.unwrap_or_else(|_| {
            tracing::warn!("a person could not be read for a web push");
            true
        })
    }

    async fn read_is_agent(&self, person: UserId) -> DomainResult<bool> {
        let mut tx = self.courier.store.begin().await?;
        let is_agent = tx.is_agent(person).await?;
        tx.rollback().await?;
        Ok(is_agent)
    }

    /// Whether `person` was not told of this conversation a moment ago.
    async fn is_first(&self, person: UserId, message: &NewMessage) -> bool {
        match self.limit.is_first(message.conversation, person).await {
            Ok(true) => true,
            Ok(false) => {
                self.courier.left_out("capped");
                false
            }
            Err(_) => {
                not_noted();
                false
            }
        }
    }

    async fn tell(&self, target: &Target, message: &NewMessage, started: Instant) {
        let id = NoticeId::new(&target.who_key, message.conversation);
        let who = who(&target.who_key, message.sender);
        let expires_at = message.sent_at + TimeDelta::from_std(LIFETIME).unwrap_or_default();
        let letter = Letter {
            payload: &id.notice(&who, expires_at.timestamp_millis()),
            topic: &id.topic(&target.who_key),
            urgency: Urgency::Normal,
            started,
            lifetime: LIFETIME,
        };
        let always = || std::future::ready(true);
        self.courier.send(target, &letter, always).await;
    }
}

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
