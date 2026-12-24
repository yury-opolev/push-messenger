//! Reactions reach only the clients that show them.

use push_proto::v1::{Capability, SetReaction};

use super::*;

/// Connects as a client that shows reactions.
async fn ready_with_reactions(stack: &Stack, user: Uuid, device: Uuid) -> Socket {
    let offered = i32::from(Capability::Reactions);
    let mut socket = connect(stack).await;
    let token = stack.issuer.issue(user, device, now()).0;
    let capabilities = vec![offered];
    let identify = Identify {
        token,
        capabilities,
    };
    send(&mut socket, Body::Identify(identify)).await;
    let Body::Ready(ready) = next(&mut socket).await else {
        panic!("expected Ready");
    };
    assert_eq!(ready.capabilities, [offered]);
    socket
}

#[tokio::test]
async fn a_reaction_reaches_the_clients_that_show_reactions_and_no_other() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut old = ready(&stack, alice, alice_device).await;
    let mut new = ready_with_reactions(&stack, bob, bob_device).await;
    let message = Body::Send(Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation.clone(),
        content_type: ContentType::Text.into(),
        body: b"hello Bob".to_vec(),
        ..Default::default()
    });
    send(&mut old, message).await;
    let deliver = |frame: &Body| matches!(frame, Body::Deliver(_));
    let Body::Deliver(entry) = wait_for(&mut new, deliver).await else {
        unreachable!("only a Deliver ends the wait");
    };
    wait_for(&mut old, deliver).await;

    let set = SetReaction {
        change_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation,
        message_id: entry.message_id,
        emoji: "\u{1f44d}".to_owned(),
    };
    let request = v1::Request {
        request_id: 9,
        body: Some(request::Body::SetReaction(set)),
    };
    send(&mut new, Body::Request(request)).await;
    let reaction = |frame: &Body| matches!(frame, Body::ReactionEvent(_));
    let Body::ReactionEvent(event) = wait_for(&mut new, reaction).await else {
        unreachable!("only a ReactionEvent ends the wait");
    };
    assert_eq!(event.user_id, id_bytes(bob));
    assert_eq!(event.target_sender_id, id_bytes(alice));
    assert_eq!((event.emoji.as_str(), event.rev), ("\u{1f44d}", 1));

    // The reaction was published to both; the old client hears nothing before the next Pong.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&mut old, Body::Ping(Ping {})).await;
    let not_before = |frame: &Body| matches!(frame, Body::Pong(_) | Body::ReactionEvent(_));
    assert_eq!(wait_for(&mut old, not_before).await, Body::Pong(Pong {}));
}
