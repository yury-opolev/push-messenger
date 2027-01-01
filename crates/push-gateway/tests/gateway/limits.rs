//! Limits over real connections: what a person may ask for over all of them, and how many may
//! wait to sign in.

use push_gateway::LimitsConfig;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

use super::*;

/// Another gateway of `stack` with these limits, which takes the address of a client from
/// `x-real-ip`.
async fn limited(stack: &Stack, limits: LimitsConfig) -> SocketAddr {
    let config = Config {
        client_ip_header: Some("x-real-ip".parse().unwrap()),
        ..stack.config.clone()
    };
    serving(stack, config, limits).await
}

/// Another gateway of `stack` with this configuration and these limits.
async fn serving(stack: &Stack, config: Config, limits: LimitsConfig) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let health = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = Config {
        limits,
        listen_addr: address,
        health_addr: health.local_addr().unwrap(),
        ..config
    };
    tokio::spawn(serve(config, listener, health, stack.shutdown.clone()));
    address
}

async fn dial(gateway: SocketAddr, from: &str) -> Result<Socket, tungstenite::Error> {
    let url = format!("ws://{gateway}/v1/socket");
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-real-ip", from.parse().unwrap());
    connect_async(request).await.map(|(socket, _)| socket)
}

async fn signed_in(stack: &Stack, gateway: SocketAddr, user: Uuid, device: Uuid) -> Socket {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut socket = dial(gateway, "192.0.2.50").await.unwrap();
        send(&mut socket, identify(stack, user, device)).await;
        let first = socket.next().await.unwrap().unwrap();
        if let Message::Binary(frame) = first {
            assert!(matches!(decode_frame(&frame), Ok(Body::Ready(_))));
            return socket;
        }
        // The gateway has not fetched the token keys yet.
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn the_reads_and_changes_of_a_person_are_counted_over_their_devices() {
    let stack = stack().await;
    let limits = LimitsConfig {
        reads_per_minute: 2,
        changes_per_minute: 1,
        ..LimitsConfig::default()
    };
    let gateway = limited(&stack, limits).await;
    let (user, phone) = person(&stack).await;
    let laptop = Uuid::now_v7();
    let messaging = &stack.messaging;
    let added = messaging.device_registered(DeviceId(laptop), UserId(user));
    added.await.unwrap();
    let mut phone = signed_in(&stack, gateway, user, phone).await;
    let mut laptop = signed_in(&stack, gateway, user, laptop).await;
    let list = || request::Body::ListContacts(ListContacts {});
    let share =
        |share| request::Body::SetPresenceSharing(v1::SetPresenceSharing { share: Some(share) });

    for (socket, id) in [(&mut phone, 1), (&mut laptop, 2)] {
        let answer = request(socket, id, list()).await;
        assert!(matches!(answer, Body::Response(_)), "{answer:?}");
    }
    let changed = request(&mut phone, 3, share(false)).await;
    assert!(matches!(changed, Body::Response(_)), "{changed:?}");

    for body in [list(), share(true)] {
        let Body::Error(error) = request(&mut laptop, 4, body).await else {
            panic!("over the limit");
        };
        assert_eq!(error.code(), ErrorCode::RateLimited);
        assert!(error.retryable);
        assert!(error.retry_after_s.is_some_and(|after| after <= 60));
    }
}

/// Whether the gateway ended the connection, which never sent anything.
async fn is_closed(socket: &mut Socket) -> bool {
    let brief = Duration::from_millis(1000);
    match tokio::time::timeout(brief, socket.next()).await {
        Err(_) => false,
        Ok(message) => !matches!(message, Some(Ok(Message::Binary(_)))),
    }
}

fn places(unidentified: usize, unidentified_per_address: usize) -> LimitsConfig {
    LimitsConfig {
        unidentified,
        unidentified_per_address,
        ..LimitsConfig::default()
    }
}

#[tokio::test]
async fn a_new_connection_of_an_address_takes_the_place_of_its_oldest_silent_one() {
    let stack = stack().await;
    let gateway = limited(&stack, places(10, 2)).await;
    let (user, device) = person(&stack).await;
    let mut elsewhere = dial(gateway, "192.0.2.1").await.unwrap();
    let mut oldest = dial(gateway, "192.0.2.50").await.unwrap();
    let mut second = dial(gateway, "192.0.2.50").await.unwrap();

    // From the same address as the silent ones.
    let _signed_in = signed_in(&stack, gateway, user, device).await;

    assert!(is_closed(&mut oldest).await);
    assert!(!is_closed(&mut second).await);
    assert!(!is_closed(&mut elsewhere).await);
}

#[tokio::test]
async fn a_full_gateway_takes_the_place_from_the_address_that_holds_the_most() {
    let stack = stack().await;
    let gateway = limited(&stack, places(4, 3)).await;
    let (user, device) = person(&stack).await;
    let mut single = dial(gateway, "192.0.2.1").await.unwrap();
    // One subscriber: the addresses share their first 56 bits.
    let mut oldest = dial(gateway, "2001:db8:0:1200::1").await.unwrap();
    let mut second = dial(gateway, "2001:db8:0:12ff::1").await.unwrap();
    let mut other = dial(gateway, "2001:db8:0:1300::1").await.unwrap();

    let _signed_in = signed_in(&stack, gateway, user, device).await;

    assert!(is_closed(&mut oldest).await);
    for socket in [&mut single, &mut second, &mut other] {
        assert!(!is_closed(socket).await);
    }
}

/// A connection that is refused and does not answer the goodbye.
async fn refused_silently(stack: &Stack, gateway: SocketAddr, device: Uuid, user: Uuid) -> Socket {
    let mut socket = dial(gateway, "192.0.2.50").await.unwrap();
    send(&mut socket, identify(stack, user, device)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    socket
}

#[tokio::test]
async fn a_refused_sign_in_gives_way_while_it_says_goodbye() {
    let stack = stack().await;
    let gateway = limited(&stack, places(10, 1)).await;
    let (user, device) = person(&stack).await;
    drop(signed_in(&stack, gateway, user, device).await);
    // message-svc does not know this device.
    let _unknown = refused_silently(&stack, gateway, Uuid::now_v7(), user).await;
    drop(dial(gateway, "192.0.2.50").await.unwrap());

    for _ in 0..29 {
        drop(signed_in(&stack, gateway, user, device).await);
    }
    let _too_many = refused_silently(&stack, gateway, device, user).await;
    dial(gateway, "192.0.2.50").await.unwrap();
}

#[tokio::test]
async fn without_the_header_an_address_has_no_limit_of_its_own() {
    let stack = stack().await;
    let config = Config {
        client_ip_header: None,
        ..stack.config.clone()
    };
    let gateway = serving(&stack, config, places(10, 1)).await;
    let mut sockets = Vec::new();
    for _ in 0..5 {
        sockets.push(dial(gateway, "192.0.2.1").await.unwrap());
    }
    let closed = futures_util::future::join_all(sockets.iter_mut().map(is_closed)).await;
    assert_eq!(closed, [false; 5]);
}

/// Invite codes cannot be guessed at speed: after 20 redeems in an hour a user is told to
/// wait, whatever the codes (spec §5.5).
#[tokio::test]
async fn redeeming_invites_is_rate_limited() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;
    let guess = || request::Body::RedeemInvite(RedeemInvite::of("0000000000"));
    for attempt in 1..=20 {
        let Body::Error(error) = request(&mut socket, attempt, guess()).await else {
            panic!("a made-up code was redeemed");
        };
        assert_eq!(error.code(), ErrorCode::InviteNotFound);
    }
    let Body::Error(error) = request(&mut socket, 21, guess()).await else {
        panic!("a made-up code was redeemed");
    };
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert!(error.retryable);
    assert!(error.retry_after_s.is_some_and(|seconds| seconds > 3000));
    // Other requests still work.
    let list = request::Body::ListContacts(ListContacts {});
    assert!(matches!(
        request(&mut socket, 22, list).await,
        Body::Response(_)
    ));
}

/// A user's writes are limited across their devices: past 120 a minute, a write is
/// answered with a retryable `RATE_LIMITED` carrying its `client_msg_id`, and the
/// connection stays open.
#[tokio::test]
async fn writes_past_the_users_quota_are_refused_for_their_client_msg_id() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut socket = ready(&stack, alice, alice_device).await;
    let send_one = |id: Vec<u8>| {
        Body::Send(Send {
            client_msg_id: id,
            conversation_id: conversation.clone(),
            content_type: ContentType::Text.into(),
            body: b"hello".to_vec(),
            client_ts: None,
            attachments: Vec::new(),
            ..Default::default()
        })
    };
    // Paced under the frame budget (100 at once, then 20 a second).
    for sent in 0..120 {
        if sent == 90 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        send(&mut socket, send_one(id_bytes(Uuid::now_v7()))).await;
        let answer = wait_for(&mut socket, |body| {
            matches!(body, Body::SendAck(_) | Body::Error(_))
        })
        .await;
        assert!(matches!(answer, Body::SendAck(_)), "{answer:?}");
    }
    let refused_id = id_bytes(Uuid::now_v7());
    send(&mut socket, send_one(refused_id.clone())).await;
    let Body::Error(error) = wait_for(&mut socket, |body| {
        matches!(body, Body::SendAck(_) | Body::Error(_))
    })
    .await
    else {
        panic!("the 121st write of the minute was stored");
    };
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert!(error.retryable);
    assert_eq!(error.client_msg_id, Some(refused_id));
    assert!(error.retry_after_s.is_some_and(|seconds| seconds <= 60));
    send(&mut socket, Body::Ping(Ping {})).await;
    assert_eq!(
        wait_for(&mut socket, |body| matches!(body, Body::Pong(_))).await,
        Body::Pong(Pong {})
    );
}
