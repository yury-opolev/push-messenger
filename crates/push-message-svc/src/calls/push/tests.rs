mod beside_messages;
mod env;
mod failures;
mod privacy;
mod replicas;
mod video;

use std::time::{Duration, Instant};

use push_domain::calls::Timing;
use push_domain::{PushKinds, PushSubscriptionStore};
use push_proto::v1::{CallEndReason, CallStatus};
use uuid::Uuid;

use self::env::{ALL, CREATED, Env, Party, accept, cancel, invite, name_of, ring};
use crate::web_push::testing::server::{Received, Reply};

/// A call that rings for `ring_ms`.
fn short(ring_ms: i64) -> Timing {
    Timing {
        ring_ms,
        ..Timing::default()
    }
}

fn names(requests: &[Received]) -> Vec<&str> {
    let mut names: Vec<_> = requests.iter().map(name_of).collect();
    names.sort_unstable();
    names
}

const NOT_MISSED: PushKinds = PushKinds {
    calls: true,
    missed_calls: false,
    messages: false,
    sessions: push_domain::SessionKinds::UNCHOSEN,
};

/// Another device of the same person.
async fn laptop_of(env: &Env, person: Party) -> Party {
    Party {
        device: env.device_of(person.user).await,
        ..person
    }
}

/// Alice calls Bob, whose laptop does not want to hear of missed calls.
async fn ring_both(env: &Env, alice: Party, phone: Party, laptop: Party) -> Uuid {
    env.subscribe(phone, "phone", ALL).await;
    env.subscribe(laptop, "laptop", NOT_MISSED).await;
    let call = ring(&env.service, alice, phone).await;
    env.requests(2).await;
    call
}

/// For how many minutes the push service keeps each message, the shortest first. The time that
/// the message took already is rounded away.
fn lifetimes(requests: &[Received]) -> Vec<u64> {
    let minutes = |sent: &Received| sent.header("ttl").parse::<u64>().unwrap().div_ceil(60);
    let mut lifetimes: Vec<_> = requests.iter().map(minutes).collect();
    lifetimes.sort_unstable();
    lifetimes
}

#[tokio::test]
async fn a_closed_app_rings_and_gets_the_offer_when_it_opens() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let phone = env.subscribe(bob, "phone", ALL).await;

    let call = ring(&env.service, alice, bob).await;
    let news = phone.read(&env.requests(1).await);
    let sync = env.online(bob).await;

    assert_eq!(news["kind"], "ring");
    assert_eq!(sync.calls.len(), 1);
    assert_eq!(sync.calls[0].status(), CallStatus::Ringing);
    assert!(sync.calls[0].offer_sdp.is_some());
    assert!(sync.calls[0].this_device);
    accept(&env.service, bob, call).await;
    env.requests(1).await;
}

#[tokio::test]
async fn without_a_usable_subscription_the_answer_is_unreachable_as_before() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let call = || invite(&env.service, alice, bob, Uuid::now_v7());
    let unreachable = Some(CallEndReason::Unreachable);

    assert_eq!(call().await.unwrap(), unreachable, "no subscription");
    let no_calls = PushKinds {
        calls: false,
        ..ALL
    };
    env.subscribe(bob, "phone", no_calls).await;
    assert_eq!(call().await.unwrap(), unreachable, "calls are switched off");

    env.subscribe(bob, "phone", ALL).await;
    let stored = env
        .store
        .push_subscription(bob.device, bob.user, chrono::Utc::now());
    let good = stored.await.unwrap().unwrap();
    let mut off_curve = good.clone();
    off_curve.target.p256dh = [&[4][..], &[1; 64]].concat();
    let mut other_service = good;
    other_service.target.endpoint = "https://web.push.apple.com/phone".to_owned();
    for unusable in [off_curve, other_service] {
        let put = env
            .store
            .put_push_subscription(unusable, chrono::Utc::now());
        put.await.unwrap();
        assert_eq!(call().await.unwrap(), unreachable);
    }
    env.requests(0).await;
}

#[tokio::test]
async fn who_may_not_call_pushes_nothing() {
    let env = Env::new().await;
    let (stranger, bob) = (env.user().await, env.user().await);
    env.subscribe(bob, "phone", ALL).await;

    let refused = invite(&env.service, stranger, bob, Uuid::now_v7()).await;

    assert!(refused.is_err());
    env.requests(0).await;
}

/// The caller is told "busy" as before, and the busy callee is left in peace.
#[tokio::test]
async fn a_busy_person_gets_no_push() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let carol = env.user().await;
    env.befriend(carol, bob).await;
    ring(&env.service, alice, bob).await;
    env.requests(1).await;

    let reply = invite(&env.service, carol, bob, Uuid::now_v7()).await;

    assert_eq!(reply.unwrap(), Some(CallEndReason::Busy));
    env.requests(1).await;
}

/// A connected device may be a frozen page, so it gets the push too.
#[tokio::test]
async fn connected_and_other_devices_are_pushed_and_the_answering_one_is_not_told_the_end() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let laptop = Party {
        device: env.device_of(bob.user).await,
        ..bob
    };
    env.online(bob).await;
    env.subscribe(bob, "phone", ALL).await;
    env.subscribe(laptop, "laptop", ALL).await;

    let call = ring(&env.service, alice, bob).await;
    assert_eq!(names(&env.requests(2).await), ["laptop", "phone"]);
    let laptop = env.subscribe(laptop, "laptop-again", ALL).await;
    accept(&env.service, bob, call).await;

    let news = laptop.read(&env.requests(3).await);
    assert_eq!(news["kind"], "ended");
    assert_eq!(news["reason"], "answered");
}

/// For the person who was called it is a missed call, however it stopped ringing.
#[tokio::test]
async fn a_caller_who_gives_up_leaves_a_missed_call() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let laptop = laptop_of(&env, bob).await;
    let call = ring_both(&env, alice, bob, laptop).await;
    let phone = env.subscribe(bob, "phone-again", ALL).await;
    let laptop = env.subscribe(laptop, "laptop-again", NOT_MISSED).await;

    cancel(&env.service, alice, call).await;

    let requests = env.requests(4).await;
    let news = phone.read(&requests);
    assert_eq!(news["kind"], "ended");
    assert_eq!(news["reason"], "missed");
    assert_eq!(laptop.read(&requests)["reason"], "ended");
    assert_eq!(lifetimes(&requests[2..]), [5, 24 * 60]);
}

/// The caller's connection was lost while it rang. The person who was called missed it all the same.
#[tokio::test]
async fn a_caller_who_loses_the_connection_leaves_a_missed_call() {
    let no_grace = Timing {
        grace_ms: 0,
        ..Timing::default()
    };
    let env = Env::with(no_grace, |_| CREATED).await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    ring(&env.service, alice, bob).await;
    env.requests(1).await;
    let phone = env.subscribe(bob, "phone-again", ALL).await;

    env.lost(alice).await;
    env.service.sweep_once().await.unwrap();

    let requests = env.requests(2).await;
    assert_eq!(phone.read(&requests)["reason"], "missed");
    assert_eq!(lifetimes(&requests[1..]), [24 * 60]);
    let text = env.metrics.render(None);
    assert!(text.contains("push_calls_ended_total{reason=\"failed\"} 1\n"));
}

/// The page shows a ring that comes later as a missed call.
#[tokio::test]
async fn a_ring_expires_when_the_call_stops_ringing() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let phone = env.subscribe(bob, "phone", ALL).await;
    let before = env.service.redis().now().await.unwrap();

    ring(&env.service, alice, bob).await;

    let after = env.service.redis().now().await.unwrap();
    let news = phone.read(&env.requests(1).await);
    let expires_at = news["expires_at"].as_i64().unwrap();
    assert!((before + 45_000..=after + 45_000).contains(&expires_at));
}

/// The device found no call when it connected, so the call has to look for it once more.
#[tokio::test]
async fn a_device_that_connects_while_the_push_is_planned_rings_by_itself() {
    let env = Env::new().await;
    let (replica, mut gate) = env.gated_replica().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    gate.close();

    let connects_meanwhile = async {
        gate.is_reached().await;
        let found = env.online(bob).await;
        gate.open();
        found
    };
    let (call, found) = tokio::join!(ring(&replica, alice, bob), connects_meanwhile);

    assert_eq!(found.calls.len(), 0);
    assert_eq!(env.ringing(call).await, [bob.device]);
}

/// A device that does not want to hear of missed calls still has to stop ringing.
#[tokio::test]
async fn a_missed_call_is_named_so_only_where_that_is_wanted() {
    let env = Env::with(short(1_500), |_| CREATED).await;
    let (alice, bob) = env.friends().await;
    let laptop = laptop_of(&env, bob).await;
    ring_both(&env, alice, bob, laptop).await;
    let phone = env.subscribe(bob, "phone-again", ALL).await;
    let laptop = env.subscribe(laptop, "laptop-again", NOT_MISSED).await;

    tokio::time::sleep(Duration::from_millis(1_500)).await;
    env.service.sweep_once().await.unwrap();

    let requests = env.requests(4).await;
    assert_eq!(phone.read(&requests)["reason"], "missed");
    assert_eq!(laptop.read(&requests)["reason"], "ended");
}

#[tokio::test]
async fn six_calls_in_ten_minutes_are_pushed_and_then_only_connected_devices_ring() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    for number in 1..=6 {
        let call = ring(&env.service, alice, bob).await;
        env.requests(number * 2 - 1).await;
        cancel(&env.service, alice, call).await;
        env.requests(number * 2).await;
    }

    let reply = invite(&env.service, alice, bob, Uuid::now_v7()).await;
    assert_eq!(reply.unwrap(), Some(CallEndReason::Unreachable));
    env.online(bob).await;
    let call = ring(&env.service, alice, bob).await;
    cancel(&env.service, alice, call).await;

    env.requests(12).await;
    let text = env.metrics.render(None);
    assert!(
        text.contains("outcome=\"capped\",status=\"none\"} 2\n"),
        "{text}"
    );

    let carol = env.user().await;
    env.befriend(carol, bob).await;
    ring(&env.service, carol, bob).await;
    env.requests(13).await;
}

/// Calls that ring must not take the room of the ends of the calls before them.
#[tokio::test]
async fn a_full_queue_of_rings_leaves_room_for_ends() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;
    let phone = env.subscribe(bob, "phone-again", ALL).await;
    let sender = &env.service.push.as_ref().unwrap().sender;
    let _rings: Vec<_> = (0..super::MAX_RINGS)
        .map(|_| sender.ring_place().unwrap())
        .collect();

    assert!(sender.ring_place().is_none());
    cancel(&env.service, alice, call).await;

    assert_eq!(phone.read(&env.requests(2).await)["kind"], "ended");
    env.counted("kind=\"call\",service=\"none\",outcome=\"queue_full\",status=\"none\"} 1\n")
        .await;
}

#[tokio::test]
async fn a_push_service_that_hangs_delays_no_call() {
    let env = Env::with(Timing::default(), |_| Reply::Silence).await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let started = Instant::now();

    let call = ring(&env.service, alice, bob).await;
    cancel(&env.service, alice, call).await;
    env.online(bob).await;
    let call = ring(&env.service, alice, bob).await;
    accept(&env.service, bob, call).await;

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}
