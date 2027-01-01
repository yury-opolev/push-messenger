//! Sending the pushes of a call and noting what became of them.

use std::time::Duration;

use futures_util::future::join_all;
use push_domain::{DeviceId, PushSubscriptionStore, UserId};
use tokio::sync::mpsc;
use tokio::time::Instant;
use uuid::Uuid;

use super::ledger::{Ledger, Pushed};
use super::notice::{Ending, Facts, News, NoticeId, notice};
use super::{RINGS, Ringing, date};
use crate::web_push::counters::About;
use crate::web_push::courier::{self, Courier, not_noted};
use crate::web_push::crew::{Place, Queue};
use crate::web_push::send::{Outcome, Urgency};
use crate::web_push::target::Target;
use crate::web_push::who::who;

/// How long a push service keeps the note of a missed call for a device that is switched off.
const MISSED_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// How long it keeps any other end. That one only takes a ring away.
const ENDED_LIFETIME: Duration = Duration::from_secs(5 * 60);

pub(super) struct Sender<S> {
    pub(super) courier: Courier<S>,
    pub(super) ledger: Ledger,
    pub(super) rings: Queue,
    pub(super) ends: Queue,
    /// Takes the calls that nobody can hear.
    pub(super) give_up: mpsc::Sender<Uuid>,
}

/// Something to tell a device.
struct Letter<'a> {
    id: &'a NoticeId,
    news: News,
    facts: Facts,
    lifetime: Duration,
    expires_at_ms: i64,
}

impl<S: PushSubscriptionStore> Sender<S> {
    /// A place for the ring pushes of one call.
    pub(super) fn ring_place(&self) -> Option<Place> {
        self.place(&self.rings)
    }

    /// A place for the end pushes of one call.
    pub(super) fn end_place(&self) -> Option<Place> {
        self.place(&self.ends)
    }

    fn place(&self, queue: &Queue) -> Option<Place> {
        let place = self.courier.place(About::Calls, queue);
        if place.is_none() {
            tracing::warn!("the queue of web pushes is full; one call is left out");
        }
        place
    }

    /// The devices of `callee` that can get a ring push, if `caller` has not called too often.
    pub(super) async fn ring_targets(
        &self,
        caller: UserId,
        callee: UserId,
        now_ms: i64,
    ) -> Vec<Target> {
        let targets = self.courier.targets(callee, RINGS, date(now_ms)).await;
        if targets.is_empty() || self.is_within_cap(caller, callee).await {
            targets
        } else {
            Vec::new()
        }
    }

    async fn is_within_cap(&self, caller: UserId, callee: UserId) -> bool {
        match self.ledger.is_within_cap(caller, callee).await {
            Ok(true) => true,
            Ok(false) => {
                self.courier.left_out(About::Calls, "capped");
                false
            }
            Err(_) => {
                not_noted();
                false
            }
        }
    }

    /// Rings `targets`. No device was connected, so if every push fails for good, nobody will ever
    /// hear this call.
    pub(super) async fn ring_or_give_up(&self, ringing: Ringing, targets: Vec<Target>) {
        let outcomes = self.ring(ringing, &targets).await;
        if outcomes.iter().all(|outcome| is_for_good(*outcome)) {
            // When there is no room, the call rings to its deadline.
            let _ = self.give_up.try_send(ringing.call);
        }
    }

    /// Rings the subscribed devices of a person who also has a connected one.
    pub(super) async fn ring_beside_connected(&self, ringing: Ringing) {
        let Ringing { facts, callee, .. } = ringing;
        let targets = self.ring_targets(facts.caller, callee, ringing.now_ms);
        let targets = targets.await;
        self.ring(ringing, &targets).await;
    }

    async fn ring(&self, ringing: Ringing, targets: &[Target]) -> Vec<Outcome> {
        let Some(id) = NoticeId::random() else {
            return Vec::from([Outcome::NotSealed]);
        };
        let started = Instant::now();
        let rings = targets
            .iter()
            .map(|target| self.ring_one(ringing, target, &id, started));
        join_all(rings).await
    }

    /// Rings one device. If the call ends meanwhile, this also tells the device so.
    async fn ring_one(
        &self,
        ringing: Ringing,
        target: &Target,
        id: &NoticeId,
        started: Instant,
    ) -> Outcome {
        let left_ms = ringing.deadline_ms - ringing.now_ms;
        let lifetime = Duration::from_millis(left_ms.max(0).unsigned_abs());
        let letter = Letter {
            id,
            news: News::Rings,
            facts: ringing.facts,
            lifetime,
            expires_at_ms: ringing.deadline_ms,
        };
        let may_ring = || async {
            let may_ring = self.ledger.start(ringing.call, target.device, id, left_ms);
            may_ring.await.unwrap_or_else(|_| {
                not_noted();
                false
            })
        };
        let outcome = self.send(target, &letter, started, may_ring).await;
        // Without an answer the push may have arrived all the same.
        let may_have_arrived = matches!(outcome, Outcome::Accepted | Outcome::Unreachable);
        let finished = self
            .ledger
            .finish(ringing.call, target.device, may_have_arrived)
            .await;
        match finished {
            Ok(Some(ending)) => {
                self.tell(target, id, ringing.facts, ending).await;
            }
            Ok(None) => {}
            Err(_) => not_noted(),
        }
        outcome
    }

    /// Notes the end of a call. Answers whom to tell.
    pub(super) async fn end(
        &self,
        call: Uuid,
        ending: Ending,
        answering: Option<DeviceId>,
    ) -> Option<Pushed> {
        let pushed = self.ledger.end(call, ending, answering).await;
        pushed.unwrap_or_else(|_| {
            not_noted();
            None
        })
    }

    /// Tells the devices in `pushed` that the call no longer rings. Their subscriptions are read
    /// again: a device that was signed out meanwhile gets nothing.
    pub(super) async fn tell_end(
        &self,
        pushed: Pushed,
        facts: Facts,
        callee: UserId,
        ending: Ending,
        now_ms: i64,
    ) {
        let id = &pushed.id;
        let all = pushed.devices.iter().map(|device| async move {
            let stored = self
                .courier
                .store
                .push_subscription(*device, callee, date(now_ms));
            let stored = stored.await.ok().flatten()?;
            let target = Target::new(&stored, self.courier.services())?;
            self.tell(&target, id, facts, ending).await;
            Some(())
        });
        join_all(all).await;
    }

    /// Tells one device that the call no longer rings. A device that does not want to hear of
    /// missed calls still has to stop ringing, so it is told only that the call is over.
    async fn tell(&self, target: &Target, id: &NoticeId, facts: Facts, ending: Ending) {
        let ending = match ending {
            Ending::Missed if !target.kinds.missed_calls => Ending::Ended,
            other => other,
        };
        let lifetime = match ending {
            Ending::Missed => MISSED_LIFETIME,
            Ending::Answered | Ending::Ended => ENDED_LIFETIME,
        };
        let letter = Letter {
            id,
            news: News::Over(ending),
            facts,
            lifetime,
            expires_at_ms: (chrono::Utc::now() + lifetime).timestamp_millis(),
        };
        let always = || std::future::ready(true);
        self.send(target, &letter, Instant::now(), always).await;
    }

    /// Hands `letter` to the push service. `is_wanted` is asked before each try.
    async fn send<F>(
        &self,
        target: &Target,
        letter: &Letter<'_>,
        started: Instant,
        is_wanted: impl Fn() -> F,
    ) -> Outcome
    where
        F: Future<Output = bool>,
    {
        let Facts { caller, is_video } = letter.facts;
        let who = who(&target.who_key, caller);
        let payload = notice(letter.id, letter.news, &who, is_video, letter.expires_at_ms);
        let ready = courier::Letter {
            about: About::Calls,
            payload: &payload,
            topic: &letter.id.topic(&target.who_key),
            urgency: Urgency::High,
            started,
            lifetime: letter.lifetime,
        };
        self.courier.send(target, &ready, is_wanted).await
    }
}

/// Whether a ring push with this outcome never arrives.
fn is_for_good(outcome: Outcome) -> bool {
    match outcome {
        Outcome::Gone | Outcome::Rejected(_) | Outcome::NotSealed => true,
        Outcome::Accepted | Outcome::Busy(_) | Outcome::Unreachable | Outcome::TooLate => false,
    }
}
