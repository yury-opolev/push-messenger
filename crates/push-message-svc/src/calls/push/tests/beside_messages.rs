//! Calls while there are too many messages.

use std::time::{Duration, Instant};

use push_domain::PushKinds;
use push_domain::calls::Timing;

use super::env::{ALL, CREATED, Env, cancel, name_of, ring};
use crate::message_push::testing::{MESSAGES, new_message, push_on};
use crate::message_push::{MAX_MESSAGES, MessageListener};
use crate::web_push::testing::server::Reply;

/// A push service that hangs takes all the requests for messages, and the queue of messages is
/// full. A call still rings and ends on time.
#[tokio::test]
async fn too_many_messages_hold_up_no_call() {
    let env = Env::with(Timing::default(), |name| match name {
        "phone" => CREATED,
        _ => Reply::Silence,
    })
    .await;
    let (alice, bob) = env.friends().await;
    let carol = env.user().await;
    env.subscribe_many(carol, "silent", 40, MESSAGES).await;
    let wants_all = PushKinds {
        messages: true,
        ..ALL
    };
    env.subscribe(bob, "phone", wants_all).await;
    let messages = push_on(&env, &env.database.url()).await;
    for _ in 0..=MAX_MESSAGES {
        messages.stored(new_message(alice.user, carol.user));
    }
    env.arrived(32).await;
    env.counted("kind=\"message\",service=\"none\",outcome=\"queue_full\",status=\"none\"} 1\n")
        .await;
    let started = Instant::now();

    let call = ring(&env.service, alice, bob).await;
    env.arrived(33).await;
    cancel(&env.service, alice, call).await;
    env.arrived(34).await;

    assert!(started.elapsed() < Duration::from_secs(3), "{started:?}");
    let requests = env.server.received();
    assert_eq!(
        requests[32..].iter().map(name_of).collect::<Vec<_>>(),
        ["phone"; 2]
    );
}
