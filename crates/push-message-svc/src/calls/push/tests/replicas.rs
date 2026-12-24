//! Several replicas share the calls, also while an older version is being replaced.

use push_domain::{DeviceId, UserId};
use uuid::Uuid;

use super::super::ledger::Ledger;
use super::super::notice::{Ending, NoticeId};
use super::env::{ALL, Env, accept, cancel, ring, trickle};
use crate::calls::redis::call_key;

#[tokio::test]
async fn another_replica_ends_what_this_one_rang() {
    let env = Env::new().await;
    let other = env.replica().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;

    cancel(&other, alice, call).await;

    let requests = env.requests(2).await;
    assert_eq!(requests[0].header("topic"), requests[1].header("topic"));
}

/// The older version writes the record again without what it does not know.
#[tokio::test]
async fn an_older_replica_that_rewrites_the_call_loses_nothing() {
    let env = Env::new().await;
    let older = env.older_replica().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;

    trickle(&older, alice, call).await;
    cancel(&env.service, alice, call).await;

    let requests = env.requests(2).await;
    assert_eq!(requests[0].header("topic"), requests[1].header("topic"));
}

/// The older version does not tell anybody. The notification runs out by itself.
#[tokio::test]
async fn an_older_replica_can_end_a_call_that_was_pushed() {
    let env = Env::new().await;
    let older = env.older_replica().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;

    cancel(&older, alice, call).await;

    env.requests(1).await;
    let next = ring(&env.service, alice, bob).await;
    assert_ne!(next, call);
    env.requests(2).await;
}

#[tokio::test]
async fn a_call_that_an_older_replica_started_ends_without_a_push() {
    let env = Env::new().await;
    let older = env.older_replica().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    env.online(bob).await;

    let call = ring(&older, alice, bob).await;
    accept(&env.service, bob, call).await;

    env.requests(0).await;
}

/// The hash of the ledger by itself, with a call record that only has to be there.
struct Notes {
    env: Env,
    ledger: Ledger,
    call: Uuid,
    device: DeviceId,
    id: NoticeId,
}

impl Notes {
    async fn new() -> Self {
        let env = Env::new().await;
        let notes = Self {
            ledger: Ledger::new(env.service.redis()),
            env,
            call: Uuid::now_v7(),
            device: DeviceId::new(),
            id: NoticeId::random().unwrap(),
        };
        notes
            .redis(&["HSET", &call_key(notes.call), "ver", "1"])
            .await;
        notes
    }

    async fn redis(&self, command: &[&str]) -> i64 {
        let mut built = redis::cmd(command[0]);
        built.arg(&command[1..]);
        built
            .query_async(&mut self.env.redis().await)
            .await
            .unwrap()
    }

    async fn keys(&self, pattern: &str) -> Vec<String> {
        let mut keys = redis::cmd("KEYS");
        keys.arg(pattern);
        keys.query_async(&mut self.env.redis().await).await.unwrap()
    }

    async fn start(&self) -> bool {
        let start = self.ledger.start(self.call, self.device, &self.id, 45_000);
        start.await.unwrap()
    }

    async fn finish(&self, may_have_arrived: bool) -> Option<Ending> {
        let finish = self.ledger.finish(self.call, self.device, may_have_arrived);
        finish.await.unwrap()
    }

    /// The devices to tell, when `answering` answered.
    async fn end(&self, ending: Ending, answering: Option<DeviceId>) -> Vec<DeviceId> {
        let end = self.ledger.end(self.call, ending, answering).await.unwrap();
        end.map(|pushed| pushed.devices).unwrap_or_default()
    }
}

#[tokio::test]
async fn one_side_tells_the_end_and_only_once() {
    let notes = Notes::new().await;
    assert!(notes.start().await);
    assert_eq!(notes.finish(true).await, None);

    assert_eq!(notes.end(Ending::Missed, None).await, [notes.device]);
    assert_eq!(notes.end(Ending::Ended, None).await, []);
    assert!(!notes.start().await, "a call that ended rings nobody");
}

#[tokio::test]
async fn a_ring_on_its_way_takes_the_end_along() {
    let notes = Notes::new().await;
    assert!(notes.start().await);

    assert_eq!(notes.end(Ending::Missed, None).await, []);

    assert_eq!(notes.finish(true).await, Some(Ending::Missed));
}

#[tokio::test]
async fn the_answering_device_is_told_nothing_even_when_its_ring_is_late() {
    let notes = Notes::new().await;
    assert!(notes.start().await);

    assert_eq!(notes.end(Ending::Answered, Some(notes.device)).await, []);

    assert_eq!(notes.finish(true).await, None);
}

#[tokio::test]
async fn a_ring_that_did_not_arrive_needs_no_end() {
    let notes = Notes::new().await;
    assert!(notes.start().await);
    assert_eq!(notes.finish(false).await, None);

    assert_eq!(notes.end(Ending::Ended, None).await, []);
}

/// An older version deletes the record and writes no end.
#[tokio::test]
async fn a_call_whose_record_is_gone_is_over() {
    let notes = Notes::new().await;
    assert!(notes.start().await);

    notes.redis(&["DEL", &call_key(notes.call)]).await;

    assert_eq!(notes.finish(true).await, Some(Ending::Ended));
    assert!(!notes.start().await);
}

#[tokio::test]
async fn nothing_stays_in_redis_for_ever() {
    let notes = Notes::new().await;
    notes.start().await;
    let ledger = &notes.ledger;
    let (one, other) = (UserId::new(), UserId::new());
    for _ in 0..6 {
        assert!(ledger.is_within_cap(one, other).await.unwrap());
    }
    assert!(!ledger.is_within_cap(one, other).await.unwrap());
    assert!(ledger.is_within_cap(other, one).await.unwrap());

    let hash = format!("calls:{{calls}}:push:{}", notes.call);
    assert!((75_000..=105_000).contains(&notes.redis(&["PTTL", &hash]).await));
    let counters = notes.keys("*push-cap*").await;
    assert_eq!(counters.len(), 2);
    for counter in &counters {
        assert!((500..=600).contains(&notes.redis(&["TTL", counter]).await));
        for person in [one, other] {
            assert!(!counter.contains(&person.0.to_string()), "{counter}");
        }
    }
    notes.end(Ending::Ended, None).await;
    assert!((90_000..=120_000).contains(&notes.redis(&["PTTL", &hash]).await));
}
