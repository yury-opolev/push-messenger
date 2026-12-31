//! Who keeps the connection when there are two: of one device the newest, and of the agent of a
//! session the first device. And how a person hears that their computers changed.

use push_domain::ComputerId;

use super::*;

/// Spec §7.3, §7.4: the newest connection of a device wins; the older one is told it was
/// opened elsewhere (4007), not that the device was removed (4003).
#[tokio::test]
async fn a_newer_connection_of_the_device_takes_over() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut first = ready(&stack, user, device).await;
    let mut second = ready(&stack, user, device).await;
    assert_eq!(close_code(&mut first).await, 4007);
    send(&mut second, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut second).await, Body::Pong(Pong {}));
}

/// A session agent of a new owner, and two devices of it.
async fn session_agent(stack: &Stack) -> (Uuid, [Uuid; 2]) {
    let (owner, _) = person(stack).await;
    let (agent, devices) = (Uuid::now_v7(), [Uuid::now_v7(), Uuid::now_v7()]);
    stack
        .messaging
        .enroll_session_agent(UserId(owner), UserId(agent), ComputerId::new())
        .await
        .unwrap();
    for device in devices {
        stack
            .messaging
            .device_registered(DeviceId(device), UserId(agent))
            .await
            .unwrap();
    }
    (agent, devices)
}

/// How a try to connect ends: `None` when it is ready.
async fn refusal(stack: &Stack, user: Uuid, device: Uuid) -> (Socket, Option<u16>) {
    let mut socket = connect(stack).await;
    send(&mut socket, identify(stack, user, device)).await;
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
    match message.unwrap().unwrap().unwrap() {
        Message::Close(frame) => (socket, Some(frame.unwrap().code.into())),
        _ => (socket, None),
    }
}

#[tokio::test]
async fn a_second_device_of_a_session_agent_is_refused_until_the_first_is_gone() {
    let stack = stack().await;
    let (agent, [first, second]) = session_agent(&stack).await;
    let mut held = ready(&stack, agent, first).await;
    assert_eq!(refusal(&stack, agent, second).await.1, Some(4008));
    // The first one noticed nothing.
    send(&mut held, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut held).await, Body::Pong(Pong {}));

    // A program whose network was away comes back at once, on the same device.
    let mut again = ready(&stack, agent, first).await;
    assert_eq!(close_code(&mut held).await, 4007);
    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(refusal(&stack, agent, second).await.1, Some(4008));

    again.close(None).await.unwrap();
    let mut code = Some(4008);
    for _ in 0..50 {
        code = refusal(&stack, agent, second).await.1;
        if code.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(code, None, "the place never became free");
}

#[tokio::test]
async fn people_and_other_agents_connect_with_every_device() {
    let stack = stack().await;
    let (owner, phone) = person(&stack).await;
    let tablet = Uuid::now_v7();
    let messaging = &stack.messaging;
    messaging
        .device_registered(DeviceId(tablet), UserId(owner))
        .await
        .unwrap();
    let mut first = ready(&stack, owner, phone).await;
    drop(ready(&stack, owner, tablet).await);
    send(&mut first, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut first).await, Body::Pong(Pong {}));
}

#[tokio::test]
async fn changed_computers_ring_only_on_devices_that_ask_for_it() {
    let stack = stack().await;
    let (owner, new) = person(&stack).await;
    let old = Uuid::now_v7();
    let messaging = &stack.messaging;
    messaging
        .device_registered(DeviceId(old), UserId(owner))
        .await
        .unwrap();
    let mut old_socket = ready(&stack, owner, old).await;
    let mut new_socket = connect(&stack).await;
    let Body::Identify(mut hello) = identify(&stack, owner, new) else {
        panic!("not an Identify");
    };
    hello.capabilities = vec![v1::Capability::Computers.into()];
    send(&mut new_socket, Body::Identify(hello)).await;
    wait_for(&mut new_socket, |frame| matches!(frame, Body::Ready(_))).await;

    messaging.computers_changed(UserId(owner)).await;
    let is_event = |frame: &Body| matches!(frame, Body::ComputersEvent(_));
    wait_for(&mut new_socket, is_event).await;
    // The ring has passed the gateway, so the old device would have it by now.
    send(&mut old_socket, Body::Ping(Ping {})).await;
    let is_answer = |frame: &Body| is_event(frame) || matches!(frame, Body::Pong(_));
    assert_eq!(
        wait_for(&mut old_socket, is_answer).await,
        Body::Pong(Pong {})
    );
}

/// A session of the agent `peer`'s owner says `stated` with a text; what `peer` gets.
async fn heard(stated: Option<bool>) -> Option<bool> {
    let stack = stack().await;
    let messaging = &stack.messaging;
    let (owner, _) = person(&stack).await;
    let mut sessions = Vec::new();
    for _ in 0..2 {
        let (agent, device) = (Uuid::now_v7(), Uuid::now_v7());
        messaging
            .enroll_session_agent(UserId(owner), UserId(agent), ComputerId::new())
            .await
            .unwrap();
        messaging
            .device_registered(DeviceId(device), UserId(agent))
            .await
            .unwrap();
        sessions.push((agent, device));
    }
    let [(from, from_device), (to, to_device)] = sessions[..] else {
        unreachable!()
    };
    messaging
        .contact_request(UserId(from), UserId(to))
        .await
        .unwrap();
    let chat = messaging.open_direct(UserId(from), UserId(to)).await;
    let mut sender = ready(&stack, from, from_device).await;
    let mut receiver = ready(&stack, to, to_device).await;
    let text = Body::Send(v1::Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: id_bytes(chat.unwrap().0),
        content_type: ContentType::Text.into(),
        body: b"approvals are on".to_vec(),
        approvals_off: stated,
        ..v1::Send::default()
    });
    send(&mut sender, text).await;
    let is_text = |frame: &Body| matches!(frame, Body::Deliver(_));
    let Body::Deliver(delivered) = wait_for(&mut receiver, is_text).await else {
        unreachable!()
    };
    delivered.approvals_off
}

#[tokio::test]
async fn another_session_hears_whether_the_sender_works_without_approvals() {
    for stated in [Some(true), Some(false), None] {
        assert_eq!(heard(stated).await, stated);
    }
}
