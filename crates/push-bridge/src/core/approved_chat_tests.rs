//! The message held for a new chat, once the owner approves the chat. The server opens the
//! chat, but this device does not know it yet, and the client sends nothing into a chat it
//! does not know.

use std::sync::Arc;
use std::time::Duration;

use push_sdk::testing::{AutoGateway, FakeAuth};
use push_sdk::{
    Client, Config, ConversationId, Event, MemorySecretStore, OutgoingAction, OutgoingKind,
    OutgoingState, Platform, UserId,
};

use super::tests::{Harness, settle};
use crate::actions::{Action, ActionRequest};
use crate::backend::BackendEvent;
use crate::messenger::{Messenger, SdkMessenger, server_error};

/// The agent writes to `handle`, a user it has no chat with; the owner is asked.
async fn hold_message(h: &Harness, handle: &str) {
    let mut waiting = server_error("waiting_for_owner");
    if let push_sdk::SdkError::Server { action_id, .. } = &mut waiting {
        *action_id = Some("a-1".into());
    }
    h.messenger.fail_next("open_direct", waiting);
    let (request, _result) = ActionRequest::new(Action::SendMessage {
        to: handle.parse().unwrap(),
        text: "shall we start?".into(),
    });
    h.backend.emit(BackendEvent::Action(request));
    settle().await;
}

fn approved(h: &Harness, target: UserId, conversation: ConversationId) -> Event {
    Event::OutgoingActionChanged(OutgoingAction {
        action_id: "a-1".into(),
        agent: h.messenger.me(),
        kind: OutgoingKind::Chat,
        target: Some(target),
        conversation: Some(conversation),
        title: None,
        members: Vec::new(),
        state: OutgoingState::Approved,
        error: None,
        created_at_ms: 0,
        resolved_at_ms: Some(1),
    })
}

#[tokio::test(start_paused = true)]
async fn the_held_message_goes_into_the_approved_chat_this_device_does_not_know() {
    let h = Harness::started().await;
    let helper = h.messenger.add_user("helper", true);
    hold_message(&h, "@helper").await;
    let chat = h.messenger.approve_chat(helper);
    h.messenger.inject(approved(&h, helper, chat));
    settle().await;
    let last = h.replies().pop().unwrap();
    assert_eq!(last, "Owner approved: message to @helper sent.");
    assert_eq!(h.messenger.texts(), [(chat, "shall we start?".to_owned())]);
}

/// Why the chat is opened first: what the real client does with a chat it does not know.
#[tokio::test]
async fn the_client_sends_only_into_a_chat_it_knows() {
    let auth = FakeAuth::start().await;
    let gateway = AutoGateway::start(auth.identity.clone()).await;
    let config = Config::new(&auth.url, &gateway.url, ":memory:");
    let (client, _events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
    client
        .sign_in("a@example.com", "password", "phone", Platform::Ios)
        .await
        .unwrap();
    client.connect().unwrap();
    client
        .wait_connected(Duration::from_secs(10))
        .await
        .unwrap();
    let messenger = SdkMessenger::new(client).unwrap();

    let unknown = messenger.send_text(ConversationId::new(), "hi");
    let error = unknown.unwrap_err().to_string();
    assert!(error.contains("no such conversation"), "{error}");
    let opened = messenger.open_direct(UserId::new()).await.unwrap();
    assert!(messenger.send_text(opened, "hi").is_ok());
}
