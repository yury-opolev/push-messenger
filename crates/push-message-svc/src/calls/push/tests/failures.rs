//! Push services that refuse, wait or are slow.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use push_domain::calls::Timing;
use tokio_util::sync::CancellationToken;

use super::env::{ALL, CREATED, Env, GONE, Party, cancel, name_of, ring, trickle};
use crate::web_push::testing::server::Reply;

const SLOW: Reply = Reply::Slow(Duration::from_millis(800), "HTTP/1.1 201 Created");
const BUSY: Reply = Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1");

/// Runs the sweeper of the service, as the server does.
fn sweeper(env: &Env) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let shutdown = CancellationToken::new();
    let (service, stop) = (Arc::clone(&env.service), shutdown.clone());
    let task = tokio::spawn(async move { service.run_sweeper(stop).await });
    (shutdown, task)
}

/// Whether the caller's call is over within `seconds`.
async fn is_over(env: &Env, caller: Party, seconds: u32) -> bool {
    for _ in 0..seconds * 20 {
        let current = env.service.redis().user_call(caller.user).await.unwrap();
        if current.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn a_dead_address_is_deleted_and_its_new_one_is_kept() {
    let slowly_gone = Reply::Slow(Duration::from_millis(800), "HTTP/1.1 410 Gone");
    let env = Env::with(Timing::default(), move |name| match name {
        "renewed" => slowly_gone,
        _ => Reply::Head("HTTP/1.1 404 Not Found"),
    })
    .await;
    let (alice, bob) = env.friends().await;
    let laptop = Party {
        device: env.device_of(bob.user).await,
        ..bob
    };
    env.subscribe(bob, "renewed", ALL).await;
    env.subscribe(laptop, "dead", ALL).await;

    ring(&env.service, alice, bob).await;
    env.requests(2).await;
    env.subscribe(bob, "new", ALL).await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    assert!(env.is_subscribed(bob).await);
    assert!(!env.is_subscribed(laptop).await);
}

#[tokio::test]
async fn a_call_that_nobody_can_hear_ends_at_once() {
    let env = Env::with(Timing::default(), |_| GONE).await;
    let (shutdown, task) = sweeper(&env);
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;

    ring(&env.service, alice, bob).await;

    assert!(is_over(&env, alice, 20).await);
    env.requests(1).await;
    let text = env.metrics.render(None);
    assert!(text.contains("push_calls_ended_total{reason=\"unreachable\"} 1\n"));
    shutdown.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn a_call_goes_on_when_a_device_connected_or_one_push_may_arrive() {
    let env = Env::with(Timing::default(), |name| match name {
        "slow" => Reply::Slow(Duration::from_millis(800), "HTTP/1.1 410 Gone"),
        "good" => CREATED,
        _ => GONE,
    })
    .await;
    let (_shutdown, _task) = sweeper(&env);
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "slow", ALL).await;
    let (carol, dave) = env.friends().await;
    let laptop = Party {
        device: env.device_of(dave.user).await,
        ..dave
    };
    env.subscribe(dave, "dead", ALL).await;
    env.subscribe(laptop, "good", ALL).await;

    ring(&env.service, alice, bob).await;
    env.online(bob).await;
    ring(&env.service, carol, dave).await;

    env.requests(3).await;
    assert!(!is_over(&env, alice, 3).await);
    assert!(!is_over(&env, carol, 1).await);
}

/// The call may be over by then, or Redis may fail. Neither is an end, and neither stops the
/// sweeper.
#[tokio::test]
async fn giving_up_a_call_that_is_over_or_unreadable_changes_nothing() {
    let env = Env::new().await;
    let broken = uuid::Uuid::now_v7();
    let _: () = redis::cmd("SET")
        .arg(crate::calls::call_key(broken))
        .arg("not a hash")
        .query_async(&mut env.redis().await)
        .await
        .unwrap();

    env.service.end_unheard(uuid::Uuid::now_v7()).await;
    env.service.end_unheard(broken).await;

    let text = env.metrics.render(None);
    assert!(text.contains("push_calls_ended_total{reason=\"unreachable\"} 0\n"));
}

/// The end waits for its own ring, whoever ends the call.
#[tokio::test]
async fn an_end_follows_a_ring_that_is_still_on_its_way() {
    let env = Env::with(Timing::default(), |name| match name {
        "slow" => SLOW,
        _ => CREATED,
    })
    .await;
    let other = env.replica().await;
    let (alice, bob) = env.friends().await;
    let phone = env.subscribe(bob, "slow", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.arrived(1).await;
    let rung = Instant::now();

    cancel(&other, alice, call).await;
    env.arrived(2).await;

    assert!(
        rung.elapsed() >= Duration::from_millis(700),
        "{:?}",
        rung.elapsed()
    );
    let requests = env.requests(2).await;
    assert_eq!(phone.read(&requests[..1])["kind"], "ring");
}

/// The push service got the ring, and its answer was lost. The device may ring, so it has to hear
/// of the end.
#[tokio::test]
async fn a_ring_without_an_answer_counts_as_one_that_arrived() {
    let env = Env::with(Timing::default(), |_| Reply::Head("not an answer")).await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.counted("outcome=\"unreachable\",status=\"none\"} 1\n")
        .await;

    cancel(&env.service, alice, call).await;

    // Nobody tries such a ring again, so the second one is the end.
    env.requests(2).await;
}

/// As many devices as may be sent to at a time are told to wait. The next one does not wait.
#[tokio::test]
async fn a_service_that_asks_to_wait_holds_up_nobody_else() {
    let env = Env::with(Timing::default(), |name| match name {
        "good" => CREATED,
        _ => Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 15"),
    })
    .await;
    let (alice, bob) = env.friends().await;
    env.subscribe_many(bob, "busy", 32, ALL).await;
    let (carol, dave) = env.friends().await;
    env.subscribe(dave, "good", ALL).await;
    ring(&env.service, alice, bob).await;
    env.arrived(32).await;
    let asked = Instant::now();

    ring(&env.service, carol, dave).await;
    env.arrived(33).await;

    assert!(asked.elapsed() < Duration::from_secs(8), "{asked:?}");
    assert_eq!(name_of(&env.requests(33).await[32]), "good");
}

/// All places are taken when the pause is over, so the second try waits until one is free.
#[tokio::test]
async fn a_second_try_needs_a_place_too() {
    const ANSWERS_AFTER: Duration = Duration::from_millis(4_500);
    let tries = AtomicUsize::new(0);
    let env = Env::with(Timing::default(), move |name| match name {
        "busy" if tries.fetch_add(1, Ordering::SeqCst) == 0 => {
            Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3")
        }
        "busy" => CREATED,
        _ => Reply::Slow(ANSWERS_AFTER, "HTTP/1.1 201 Created"),
    })
    .await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "busy", ALL).await;
    let (carol, dave) = env.friends().await;
    env.subscribe_many(dave, "slow", 32, ALL).await;
    ring(&env.service, alice, bob).await;
    env.arrived(1).await;
    let all_are_free = Instant::now();

    ring(&env.service, carol, dave).await;
    env.arrived(34).await;

    let waited = all_are_free.elapsed();
    assert!(waited >= ANSWERS_AFTER, "{waited:?}");
    assert_eq!(name_of(&env.requests(34).await[33]), "busy");
}

/// The first try did not arrive. After the end there is nothing to ring and nothing to take away.
#[tokio::test]
async fn a_call_that_ended_is_not_tried_again() {
    let env = Env::with(Timing::default(), |_| BUSY).await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;

    cancel(&env.service, alice, call).await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;

    env.requests(1).await;
}

#[tokio::test]
async fn a_busy_service_is_tried_again_while_the_call_rings() {
    let tries = AtomicUsize::new(0);
    let env = Env::with(Timing::default(), move |_| {
        match tries.fetch_add(1, Ordering::SeqCst) {
            0 => BUSY,
            _ => CREATED,
        }
    })
    .await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;

    let call = ring(&env.service, alice, bob).await;
    trickle(&env.service, alice, call).await;
    let requests = env.requests(2).await;

    assert_eq!(name_of(&requests[1]), "phone");
    cancel(&env.service, alice, call).await;
    env.requests(3).await;
}

/// With web push off, the sweeper ends missed calls and stops as it always did.
#[tokio::test]
async fn the_sweeper_works_without_web_push() {
    let env = Env::with(super::short(500), |_| CREATED).await;
    let older = env.older_replica().await;
    let (alice, bob) = env.friends().await;
    env.online(bob).await;
    ring(&env.service, alice, bob).await;
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let task = tokio::spawn(async move { older.run_sweeper(stop).await });

    assert!(is_over(&env, alice, 20).await);

    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(1), task).await;
    stopped.expect("it stops at once").unwrap();
}

#[tokio::test]
async fn shutdown_lets_a_push_finish() {
    let env = Env::with(Timing::default(), |_| SLOW).await;
    let (shutdown, task) = sweeper(&env);
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    ring(&env.service, alice, bob).await;
    env.arrived(1).await;

    shutdown.cancel();
    task.await.unwrap();

    let text = env.metrics.render(None);
    assert!(
        text.contains("outcome=\"accepted\",status=\"2xx\"} 1\n"),
        "{text}"
    );
}

/// Without the keys of the ledger there is no push, and the call goes on.
#[tokio::test]
async fn without_a_place_to_note_a_push_there_is_none() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    env.online(bob).await;
    let call = uuid::Uuid::now_v7();
    let _: () = redis::cmd("SET")
        .arg(format!("calls:{{calls}}:push:{call}"))
        .arg("not a hash")
        .query_async(&mut env.redis().await)
        .await
        .unwrap();

    let reply = super::env::invite(&env.service, alice, bob, call).await;

    assert_eq!(reply.unwrap(), None);
    cancel(&env.service, alice, call).await;
    env.requests(0).await;
}
