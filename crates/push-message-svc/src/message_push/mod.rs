//! Web pushes about new messages and about the person's own sessions, for people whose app is closed.
//!
//! **Who gets one.** Every subscribed device that wants messages, of every other current member of
//! the conversation. It also goes to a connected device: the server cannot know whether its page is
//! frozen. Agents get none, and an answer to a card makes none.
//!
//! **Sessions.** A message of the person's own session goes by choices of its own. A card that waits
//! for an answer is a question. [`MessagePush::finished`] tells of an end of work, and of a question
//! that went out as a text. Whose session it
//! is comes from the store.
//!
//! **How many.** One for the messages of a conversation and a person in 30 seconds. The questions
//! and the ends of work of a session have limits of their own, see [`limit`].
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
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::join_all;
use push_domain::{
    AgentOwnerTx, ContentType, ConversationId, DomainResult, FinishedWork, NewMessage, PushKind,
    PushKinds, Store, Tx, UserId,
};
use redis::RedisResult;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use self::limit::Limit;
use self::notice::{NoticeId, topic};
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

/// Hears of each stored message and each end of work. It hides which store is behind it.
#[async_trait]
pub(crate) trait MessageListener: Send + Sync {
    /// Returns at once.
    fn stored(&self, message: NewMessage);
    /// Returns at once.
    fn finished(&self, work: FinishedWork);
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
            courier: Courier::new(store, client, services, metrics),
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
        let Some(place) = self.sender.courier.place(About::Messages, &self.queue) else {
            return;
        };
        let (sender, started) = (Arc::clone(&self.sender), Instant::now());
        self.sender.courier.crew.spawn(place, async move {
            let people = message.recipients.iter();
            join_all(people.map(|person| sender.tell_person(*person, &message, started))).await;
        });
    }

    fn finished(&self, work: FinishedWork) {
        let about = if work.asks {
            About::SessionQuestions
        } else {
            About::SessionFinished
        };
        let Some(place) = self.sender.courier.place(about, &self.queue) else {
            return;
        };
        let (sender, started) = (Arc::clone(&self.sender), Instant::now());
        self.sender.courier.crew.spawn(place, async move {
            let calls = sender.calls_of_work(work, about);
            let news = News {
                conversation: work.conversation,
                from: work.session,
                at: work.at,
                started,
            };
            sender.tell_in_time(calls, news).await;
        });
    }

    async fn drain(&self) {
        self.sender.courier.crew.drain().await;
    }
}

/// A device to tell, and of what.
type Call = (Target, About);

/// What all devices are told of.
#[derive(Clone, Copy)]
struct News {
    conversation: ConversationId,
    from: UserId,
    at: DateTime<Utc>,
    started: Instant,
}

/// Who the recipient of a message is to its sender.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recipient {
    /// Agents get no push.
    Agent,
    /// The sender is a session of theirs.
    OwnerOfSession,
    Person,
}

impl Recipient {
    /// What a device of theirs with the choices `kinds` is told of. `asks`: the message is a card
    /// that waits for an answer.
    fn hears(self, asks: bool, kinds: PushKinds) -> Option<About> {
        let wants = |kind| kinds.include(kind);
        match self {
            Self::Agent => None,
            Self::Person => wants(PushKind::Message).then_some(About::Messages),
            Self::OwnerOfSession if asks && wants(PushKind::SessionQuestion) => {
                Some(About::SessionQuestions)
            }
            Self::OwnerOfSession => wants(PushKind::SessionMessage).then_some(About::Messages),
        }
    }
}

impl<S: Store> Sender<S> {
    async fn tell_person(&self, person: UserId, message: &NewMessage, started: Instant) {
        let news = News {
            conversation: message.conversation,
            from: message.sender,
            at: message.sent_at,
            started,
        };
        self.tell_in_time(self.calls(person, message), news).await;
    }

    async fn tell_in_time(&self, calls: impl Future<Output = Vec<Call>>, news: News) {
        let Ok(calls) = tokio::time::timeout_at(news.started + HAND_OVER, calls).await else {
            tracing::warn!("the web push subscriptions could not be read in time");
            return;
        };
        let all = calls.iter();
        join_all(all.map(|(target, about)| self.tell(target, *about, news))).await;
    }

    /// The devices of `person` to tell of `message` now.
    async fn calls(&self, person: UserId, message: &NewMessage) -> Vec<Call> {
        let mut calls = self.wanting(person, message).await;
        for about in [About::Messages, About::SessionQuestions] {
            let is_it = |call: &Call| call.1 == about;
            if calls.iter().any(is_it) && !self.is_within(about, person, message).await {
                calls.retain(|call| !is_it(call));
            }
        }
        calls
    }

    /// The devices of `person` that want to hear of `message`. For nearly everybody without one,
    /// this is a single read.
    async fn wanting(&self, person: UserId, message: &NewMessage) -> Vec<Call> {
        let _turn = self.lookups.acquire().await;
        let (kind, now) = (PushKind::AnyMessage, message.sent_at);
        let targets = self.courier.targets(person, kind, now).await;
        if targets.is_empty() {
            return Vec::new();
        }
        let recipient = self.recipient(person, message.sender).await;
        let calls = targets.into_iter().filter_map(|target| {
            let about = recipient.hears(message.asks, target.kinds)?;
            Some((target, about))
        });
        calls.collect()
    }

    /// The devices of the owner to tell of `work` now.
    async fn calls_of_work(&self, work: FinishedWork, about: About) -> Vec<Call> {
        let kind = if work.asks {
            PushKind::SessionQuestion
        } else {
            PushKind::SessionFinished
        };
        let turn = self.lookups.acquire().await;
        let targets = self.courier.targets(work.owner, kind, work.at).await;
        drop(turn);
        if targets.is_empty() {
            return Vec::new();
        }
        let (session, owner) = (work.session, work.owner);
        let within = if work.asks {
            self.limit.is_within_questions(session, owner).await
        } else {
            self.limit.is_within_ends(session, owner).await
        };
        if !self.may_tell(about, within) {
            return Vec::new();
        }
        targets.into_iter().map(|target| (target, about)).collect()
    }

    /// An agent, when the two cannot be read.
    async fn recipient(&self, person: UserId, sender: UserId) -> Recipient {
        let read = self.read_recipient(person, sender).await;
        read.unwrap_or_else(|_| {
            tracing::warn!("a person could not be read for a web push");
            Recipient::Agent
        })
    }

    async fn read_recipient(&self, person: UserId, sender: UserId) -> DomainResult<Recipient> {
        let mut tx = self.courier.store.begin().await?;
        let recipient = if tx.is_agent(person).await? {
            Recipient::Agent
        } else if tx.session_computer(sender).await?.is_some()
            && tx.agent_owner(sender).await? == Some(person)
        {
            Recipient::OwnerOfSession
        } else {
            Recipient::Person
        };
        tx.rollback().await?;
        Ok(recipient)
    }

    /// Whether the limit for `about` lets `person` hear of `message`. If so, it counts.
    async fn is_within(&self, about: About, person: UserId, message: &NewMessage) -> bool {
        let within = if about == About::SessionQuestions {
            self.limit.is_within_questions(message.sender, person).await
        } else {
            self.limit.is_first(message.conversation, person).await
        };
        self.may_tell(about, within)
    }

    /// Whether the limit lets a push about `about` go. Without an answer there is none.
    fn may_tell(&self, about: About, is_within: RedisResult<bool>) -> bool {
        match is_within {
            Ok(true) => true,
            Ok(false) => {
                self.courier.left_out(about, "capped");
                false
            }
            Err(_) => {
                not_noted();
                false
            }
        }
    }

    async fn tell(&self, target: &Target, about: About, news: News) {
        let key = &target.who_key;
        // An older app reads each of them as a message.
        let kind = if target.kinds.sessions.are_known {
            about
        } else {
            About::Messages
        };
        let expires_at = news.at + TimeDelta::from_std(LIFETIME).unwrap_or_default();
        let id = NoticeId::new(key, news.conversation);
        let who = who(key, news.from);
        let letter = Letter {
            about,
            payload: &id.notice(kind.name(), &who, expires_at.timestamp_millis()),
            topic: &topic(about, key, news.conversation),
            urgency: Urgency::Normal,
            started: news.started,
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
