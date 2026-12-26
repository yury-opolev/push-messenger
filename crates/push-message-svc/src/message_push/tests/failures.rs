//! Push services that hang or refuse, a Redis that is away, a full queue, and the shutdown.

use std::time::{Duration, Instant};

use super::super::MAX_MESSAGES;
use super::{Env, MESSAGES, MessageListener, new_message, push_on};
use crate::web_push::testing::gate::Gate;
use crate::web_push::testing::server::Reply;
use crate::web_push::testing::world::{CREATED, GONE, Ground};

/// Sends a message, which must not wait for anything.
async fn sends_at_once(env: &Env) {
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    let started = Instant::now();

    env.send(alice, chat).await;

    assert!(started.elapsed() < Duration::from_secs(1), "{started:?}");
}

#[tokio::test]
async fn a_push_service_that_hangs_delays_no_message() {
    let env = Env::with(|_| Reply::Silence).await;

    sends_at_once(&env).await;

    env.arrived(1).await;
}

/// Without the limit there is no push. The message is stored all the same.
#[tokio::test]
async fn a_redis_that_does_not_answer_delays_no_message_and_makes_no_push() {
    let ground = Ground::new(|_| CREATED).await;
    let mut gate = Gate::start(&ground.database.address()).await;
    let url = ground.database.url_at(&gate.address);
    let env = Env::over(ground, &url).await;
    gate.close();

    sends_at_once(&env).await;

    gate.is_reached().await;
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    env.requests(0).await;
}

#[tokio::test]
async fn a_full_queue_leaves_the_push_out_and_counts_it() {
    let env = Env::with(|_| Reply::Silence).await;
    let (alice, bob, _) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    let push = push_on(&env, &env.database.url()).await;
    let places: Vec<_> = (0..MAX_MESSAGES).map(|_| push.queue.place()).collect();
    assert!(places.iter().all(Option::is_some));

    push.stored(new_message(alice.user, bob.user));

    env.counted("kind=\"message\",service=\"none\",outcome=\"queue_full\",status=\"none\"} 1\n")
        .await;
    env.requests(0).await;
    drop(places);
    push.stored(new_message(alice.user, bob.user));
    env.requests(1).await;
}

#[tokio::test]
async fn a_dead_address_is_deleted() {
    let env = Env::with(|_| GONE).await;
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;

    env.send(alice, chat).await;
    env.requests(1).await;

    assert!(!env.is_subscribed(bob).await);
}

#[tokio::test]
async fn shutdown_lets_a_push_finish() {
    let slow = Reply::Slow(Duration::from_millis(800), "HTTP/1.1 201 Created");
    let ground = Ground::new(move |_| slow).await;
    let url = ground.database.url();
    let push = push_on(&ground, &url).await;
    let notifier = crate::notify::RedisNotifier::connect(&url).await.unwrap();
    let notifier = notifier.with_messages(std::sync::Arc::new(push));
    let env = Env(ground.with_people(notifier.clone()));
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    env.send(alice, chat).await;
    env.arrived(1).await;

    notifier.drain().await;

    let text = env.metrics.render(None);
    assert!(
        text.contains("outcome=\"accepted\",status=\"2xx\"} 1\n"),
        "{text}"
    );
}
