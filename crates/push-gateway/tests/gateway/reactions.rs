//! Reactions reach only the clients that show them.

use push_proto::v1::{Capability, ReactionsSeen, SeeReactions, SetReaction};

use super::*;

/// Connects as a client that shows what `offered` lists.
async fn ready_with(stack: &Stack, (user, device): (Uuid, Uuid), offered: &[Capability]) -> Socket {
    let capabilities: Vec<i32> = offered.iter().copied().map(i32::from).collect();
    let mut socket = connect(stack).await;
    let token = stack.issuer.issue(user, device, now()).0;
    let identify = Identify {
        token,
        capabilities: capabilities.clone(),
        ..Identify::default()
    };
    send(&mut socket, Body::Identify(identify)).await;
    let Body::Ready(ready) = next(&mut socket).await else {
        panic!("expected Ready");
    };
    assert_eq!(ready.capabilities, capabilities);
    socket
}

/// Sends a text into the conversation.
async fn say_hello(socket: &mut Socket, conversation: &[u8]) {
    let message = Body::Send(Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation.to_vec(),
        content_type: ContentType::Text.into(),
        body: b"hello".to_vec(),
        ..Default::default()
    });
    send(socket, message).await;
}

/// Reacts to the next message that arrives.
async fn react_to_the_next(socket: &mut Socket) {
    let deliver = |frame: &Body| matches!(frame, Body::Deliver(_));
    let Body::Deliver(entry) = wait_for(socket, deliver).await else {
        unreachable!("only a Deliver ends the wait");
    };
    let set = SetReaction {
        change_id: id_bytes(Uuid::now_v7()),
        conversation_id: entry.conversation_id,
        message_id: entry.message_id,
        emoji: "\u{1f44d}".to_owned(),
    };
    ask(socket, request::Body::SetReaction(set)).await;
}

async fn ask(socket: &mut Socket, body: request::Body) {
    let request = v1::Request {
        request_id: 9,
        body: Some(body),
    };
    send(socket, Body::Request(request)).await;
}

#[tokio::test]
async fn a_reaction_reaches_the_clients_that_show_reactions_and_no_other() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut old = ready(&stack, alice, alice_device).await;
    let mut new = ready_with(&stack, (bob, bob_device), &[Capability::Reactions]).await;
    say_hello(&mut old, &conversation).await;
    react_to_the_next(&mut new).await;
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

#[tokio::test]
async fn seeing_a_reaction_is_told_only_to_the_person_who_saw_it() {
    let stack = stack().await;
    let (alice, bob) = (person(&stack).await, person(&stack).await);
    let conversation_id = direct_chat(&stack, alice.0, bob.0).await;
    let both = [Capability::Reactions, Capability::ReactionsSeen];
    let mut hers = ready_with(&stack, alice, &both).await;
    let mut his = ready_with(&stack, bob, &both).await;
    say_hello(&mut hers, &conversation_id).await;
    react_to_the_next(&mut his).await;
    wait_for(&mut hers, |frame| matches!(frame, Body::ReactionEvent(_))).await;

    let see = SeeReactions {
        conversation_id: conversation_id.clone(),
        rev: 1,
    };
    ask(&mut hers, request::Body::SeeReactions(see)).await;

    let seen = wait_for(&mut hers, |frame| matches!(frame, Body::ReactionsSeen(_))).await;
    let expected = ReactionsSeen {
        conversation_id,
        rev: 1,
    };
    assert_eq!(seen, Body::ReactionsSeen(expected));

    // He hears nothing of it before the next Pong.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&mut his, Body::Ping(Ping {})).await;
    let not_before = |frame: &Body| matches!(frame, Body::Pong(_) | Body::ReactionsSeen(_));
    assert_eq!(wait_for(&mut his, not_before).await, Body::Pong(Pong {}));
}

/// The list of a client that shows unseen reactions carries them.
#[tokio::test]
async fn the_chat_list_carries_an_unseen_reaction_for_a_client_that_shows_it() {
    let stack = stack().await;
    let (alice, bob) = (person(&stack).await, person(&stack).await);
    let conversation = direct_chat(&stack, alice.0, bob.0).await;
    let both = [Capability::Reactions, Capability::ReactionsSeen];
    let mut hers = ready_with(&stack, alice, &both).await;
    let mut his = ready_with(&stack, bob, &both).await;
    say_hello(&mut hers, &conversation).await;
    react_to_the_next(&mut his).await;
    wait_for(&mut hers, |frame| matches!(frame, Body::ReactionEvent(_))).await;

    let list = request::Body::ListConversations(ListConversations::default());
    ask(&mut hers, list).await;
    let listed = |frame: &Body| match frame {
        Body::Response(answer) => matches!(answer.body, Some(response::Body::Conversations(_))),
        _ => false,
    };
    let Body::Response(v1::Response {
        body: Some(response::Body::Conversations(list)),
        ..
    }) = wait_for(&mut hers, listed).await
    else {
        unreachable!("only the list ends the wait");
    };
    assert_eq!(list.conversations[0].unseen_reactions, 1);
    let unseen = list.conversations[0].unseen_reaction.as_ref().unwrap();
    assert_eq!((unseen.user_id.clone(), unseen.rev), (id_bytes(bob.0), 1));
}
