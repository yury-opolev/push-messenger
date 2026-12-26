//! Web pushes about a call: one that says that it rings, and one that says that it is over.
//!
//! **Who gets a ring.** Every subscribed device of the callee that wants calls, also one that is
//! connected. The server cannot know better: a phone keeps its connection for up to 90 seconds
//! after its page was frozen. A page that is visible stays silent by itself.
//!
//! **Nothing here delays a call.** Everything runs in the background, with limits (see
//! [`crate::web_push::crew`]). Only a call to a person without a connected device waits, for one
//! database read and one counter in Redis, because the answer depends on them.
//!
//! **Failures.** If Redis or the database fails, there is no push, and the call goes on as it
//! would without web push. Nothing here logs a person, a device, a call or an address.

mod ledger;
mod notice;
mod send;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use push_domain::calls::{CallRecord, EndReason};
use push_domain::{DeviceId, PushKind, PushSubscriptionStore, UserId};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

use self::ledger::Ledger;
use self::notice::Ending;
use self::send::Sender;
use super::redis::RedisCalls;
use crate::metrics::Metrics;
use crate::web_push::counters::About;
use crate::web_push::courier::Courier;
use crate::web_push::crew::{Place, Queue};
use crate::web_push::endpoint::Services;
use crate::web_push::send::PushClient;
use crate::web_push::target::Target;

/// Calls whose ring pushes are waiting or on their way.
const MAX_RINGS: usize = 256;
/// Ends that are waiting or on their way. More than rings, so a flood of calls leaves room for
/// the ends of the calls before it.
const MAX_ENDS: usize = 1024;
/// How long an invite waits to learn whom it can push.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
/// Calls that wait to be given up. More only ring to their deadline.
const MAX_GIVEN_UP: usize = 256;

/// Web pushes about calls. Without it the call engine works as if there were no web push.
pub struct CallPush<S> {
    sender: Arc<Sender<S>>,
    given_up: Mutex<mpsc::Receiver<Uuid>>,
}

/// Whom a call can be pushed to, with a place in the queue. Dropping it gives the place back.
pub(super) struct RingPlan {
    targets: Vec<Target>,
    place: Place,
}

/// A ringing call, as far as its pushes need it.
#[derive(Clone, Copy)]
struct Ringing {
    call: Uuid,
    caller: UserId,
    callee: UserId,
    /// Now and the end of the ringing, both on Redis' clock.
    now_ms: i64,
    deadline_ms: i64,
}

impl<S: PushSubscriptionStore + 'static> CallPush<S> {
    /// Reads the subscriptions from `store`, keeps what it sent beside the calls in `redis`, and
    /// sends with `client` to those of `services` only.
    pub fn new(
        store: S,
        redis: &RedisCalls,
        client: PushClient,
        services: Services,
        metrics: Arc<Metrics>,
    ) -> Self {
        let (give_up, given_up) = mpsc::channel(MAX_GIVEN_UP);
        let sender = Sender {
            courier: Courier::new(About::Calls, store, client, services, metrics),
            ledger: Ledger::new(redis),
            rings: Queue::new(MAX_RINGS),
            ends: Queue::new(MAX_ENDS),
            give_up,
        };
        Self {
            sender: Arc::new(sender),
            given_up: Mutex::new(given_up),
        }
    }

    /// Whom a call of `caller` could be pushed to. `None` when there is nobody, when `caller`
    /// called `callee` too often, or when it cannot be found out in time. It counts as a call.
    pub(super) async fn plan(
        &self,
        caller: UserId,
        callee: UserId,
        now_ms: i64,
    ) -> Option<RingPlan> {
        let place = self.sender.ring_place()?;
        let targets = self.sender.ring_targets(caller, callee, now_ms);
        let targets = tokio::time::timeout(LOOKUP_TIMEOUT, targets).await.ok()?;
        (!targets.is_empty()).then_some(RingPlan { targets, place })
    }

    /// Tells the devices of `plan` that a new call rings. Without a plan, a connected device rings
    /// already, and the devices are looked up in the background.
    pub(super) fn ring(&self, record: &CallRecord, plan: Option<RingPlan>, now_ms: i64) {
        let ringing = Ringing {
            call: record.call_id,
            caller: record.caller,
            callee: record.callee,
            now_ms,
            deadline_ms: record.ring_deadline_ms,
        };
        let sender = Arc::clone(&self.sender);
        match plan {
            Some(RingPlan { targets, place }) => {
                self.sender.courier.crew.spawn(place, async move {
                    sender.ring_or_give_up(ringing, targets).await;
                })
            }
            None => {
                if let Some(place) = self.sender.ring_place() {
                    self.sender.courier.crew.spawn(place, async move {
                        sender.ring_beside_connected(ringing).await;
                    });
                }
            }
        }
    }

    /// `device` answered the call, so the others no longer ring.
    pub(super) fn answered(&self, record: &CallRecord, device: Option<DeviceId>, now_ms: i64) {
        self.over(record, Ending::Answered, device, now_ms);
    }

    /// A call is over that nobody answered. When the caller gave up or lost the connection, the
    /// person who was called missed it just as when the time ran out.
    pub(super) fn ended(&self, record: &CallRecord, reason: EndReason, now_ms: i64) {
        let ending = match reason {
            EndReason::Missed | EndReason::Cancelled | EndReason::Failed => Ending::Missed,
            _ => Ending::Ended,
        };
        self.over(record, ending, None, now_ms);
    }

    fn over(&self, record: &CallRecord, ending: Ending, answering: Option<DeviceId>, now_ms: i64) {
        let Some(place) = self.sender.end_place() else {
            return;
        };
        let sender = Arc::clone(&self.sender);
        let (call, caller, callee) = (record.call_id, record.caller, record.callee);
        self.sender.courier.crew.spawn(place, async move {
            let Some(pushed) = sender.end(call, ending, answering).await else {
                return;
            };
            sender
                .tell_end(pushed, caller, callee, ending, now_ms)
                .await;
        });
    }

    /// The next call that rings no device and whose pushes all failed for good.
    pub(super) async fn next_given_up(&self) -> Uuid {
        match self.given_up.lock().await.recv().await {
            Some(call) => call,
            None => std::future::pending().await,
        }
    }

    /// Lets the pushes under way finish, for a few seconds at most.
    pub(super) async fn drain(&self) {
        self.sender.courier.crew.drain().await;
    }
}

/// The time that Redis gave, for the database.
fn date(now_ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(now_ms).unwrap_or_default()
}

/// The subscriptions that a ring goes to.
const RINGS: PushKind = PushKind::Call;

#[cfg(test)]
mod tests;
