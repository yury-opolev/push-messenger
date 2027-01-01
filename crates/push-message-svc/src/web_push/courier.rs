//! Finds the devices of a person and hands messages to their push services, in the background.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use push_domain::{PushKind, PushSubscriptionStore, UserId};
use tokio::time::Instant;

use super::counters::About;
use super::crew::{Crew, Place, Queue};
use super::endpoint::Services;
use super::send::{Message, Outcome, PushClient, Topic, Urgency};
use super::target::Target;
use crate::metrics::Metrics;

/// How long to try to hand a message over. One that comes later is of little use, and a place
/// in the queue is not held for long.
pub(crate) const HAND_OVER: Duration = Duration::from_secs(20);

/// Sends the messages of one crew.
pub(crate) struct Courier<S> {
    pub(crate) store: S,
    client: PushClient,
    services: Services,
    metrics: Arc<Metrics>,
    pub(crate) crew: Crew,
}

/// Something to tell a device. No `Debug`: the payload is private.
pub(crate) struct Letter<'a> {
    pub(crate) about: About,
    pub(crate) payload: &'a [u8],
    pub(crate) topic: &'a Topic,
    pub(crate) urgency: Urgency,
    pub(crate) started: Instant,
    /// How long after `started` the message is of use.
    pub(crate) lifetime: Duration,
}

impl<S: PushSubscriptionStore> Courier<S> {
    pub(crate) fn new(
        store: S,
        client: PushClient,
        services: Services,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            client,
            services,
            metrics,
            crew: Crew::new(),
        }
    }

    /// A place in `queue` for a push about `about`. When it is full, that is counted.
    pub(crate) fn place(&self, about: About, queue: &Queue) -> Option<Place> {
        let place = queue.place();
        if place.is_none() {
            self.left_out(about, "queue_full");
        }
        place
    }

    /// Counts messages that were not made, for the reason `outcome`.
    pub(crate) fn left_out(&self, about: About, outcome: &'static str) {
        self.metrics.web_push.left_out(about, outcome);
    }

    /// The devices of `user` that want `kind` and can get a message.
    pub(crate) async fn targets(
        &self,
        user: UserId,
        kind: PushKind,
        now: DateTime<Utc>,
    ) -> Vec<Target> {
        let stored = self.store.push_subscriptions_for(user, kind, now).await;
        let stored = stored.unwrap_or_else(|_| {
            tracing::warn!("the web push subscriptions could not be read");
            Vec::new()
        });
        stored
            .iter()
            .filter_map(|subscription| Target::new(subscription, &self.services))
            .collect()
    }

    /// The push services that may be used.
    pub(crate) fn services(&self) -> &Services {
        &self.services
    }

    /// Hands `letter` to the push service. `is_wanted` is asked before each try.
    pub(crate) async fn send<F>(
        &self,
        target: &Target,
        letter: &Letter<'_>,
        is_wanted: impl Fn() -> F,
    ) -> Outcome
    where
        F: Future<Output = bool>,
    {
        let service = target.endpoint.service();
        let expires_at = letter.started + letter.lifetime;
        let deadline = expires_at.min(letter.started + HAND_OVER);
        let Some(turn) = self.crew.turn(service, deadline).await else {
            let outcome = Outcome::TooLate;
            self.metrics.web_push.sent(letter.about, service, outcome);
            return outcome;
        };
        if !is_wanted().await {
            return Outcome::TooLate;
        }
        let message = Message {
            payload: letter.payload,
            topic: letter.topic,
            urgency: letter.urgency,
            expires_at,
            deadline,
        };
        let (crew, is_wanted) = (&self.crew, &is_wanted);
        // The turn goes to somebody else during the pause.
        let pause = |delay| async move {
            drop(turn);
            if !crew.pause(delay).await {
                return None;
            }
            let next_turn = crew.turn(service, deadline).await?;
            is_wanted().await.then_some(next_turn)
        };
        let outcome = self
            .client
            .send_with(&target.endpoint, &target.keys, &message, pause)
            .await;
        self.metrics.web_push.sent(letter.about, service, outcome);
        if outcome == Outcome::Gone {
            self.forget(target).await;
        }
        outcome
    }

    /// Deletes a subscription that the push service no longer knows.
    async fn forget(&self, target: &Target) {
        let endpoint = target.endpoint.as_str();
        let deleted = self.store.delete_push_endpoint(target.device, endpoint);
        if deleted.await.is_err() {
            tracing::warn!("a dead web push subscription could not be deleted");
        }
    }
}

/// The error of Redis could name a key, and a key holds ids. So it is not logged.
pub(crate) fn not_noted() {
    tracing::warn!("Redis did not answer for a web push");
}
