//! The trail against a real SDK client and the SDK's fake gateway: what the bridge records
//! is what the server receives, and a gateway that does not offer agent actions gets nothing.

use std::sync::Arc;
use std::time::Duration;

use push_proto::v1::agent_action::Event;
use push_sdk::testing::{AutoGateway, FakeAuth};
use push_sdk::{Client, Config, MemorySecretStore, Platform};
use uuid::Uuid;

use super::{ActionNote, Link, Sink, Trail, TurnKey};
use crate::actions::{Action, ActionResult};

async fn connected(gateway_offers: bool) -> (Client, AutoGateway, FakeAuth) {
    let auth = FakeAuth::start().await;
    let gateway = AutoGateway::start(auth.identity.clone()).await;
    if gateway_offers {
        gateway.agent_actions_on(true);
    }
    let config = Config {
        request_timeout: Duration::from_secs(5),
        agent_actions: true,
        ..Config::new(&auth.url, &gateway.url, ":memory:")
    };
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
    (client, gateway, auth)
}

#[tokio::test]
async fn what_the_bridge_records_reaches_the_server_with_its_versions() {
    let (client, gateway, _auth) = connected(true).await;
    let trail = Trail::new();
    trail.set_backend("coda", Some("1.2.3"));
    trail.attach(Arc::new(client.clone()));
    let conversation = push_sdk::ConversationId(Uuid::now_v7());

    trail.turn_started(TurnKey::Owner, Some(conversation), false, 1_000);
    let note = ActionNote::of(&Action::Outgoing, None);
    trail.tool_call(note, &ActionResult::done("ok"), 2_000);
    trail.close().await;

    let batches = gateway.agent_batches();
    assert_eq!(batches.len(), 1, "{batches:?}");
    let versions = batches[0].versions.as_ref().unwrap();
    assert_eq!(
        (versions.backend_name.as_str(), versions.bridge.as_str()),
        ("coda", env!("CARGO_PKG_VERSION"))
    );
    assert!(matches!(batches[0].actions[0].event, Some(Event::Turn(_))));
    assert!(matches!(
        batches[0].actions[1].event,
        Some(Event::ToolCall(_))
    ));
    assert_eq!(
        batches[0].actions[0].conversation_id,
        conversation.0.as_bytes()
    );
}

#[tokio::test]
async fn a_connection_the_server_does_not_offer_agent_actions_on_sends_nothing() {
    let (client, gateway, _auth) = connected(false).await;
    let trail = Trail::new();
    trail.attach(Arc::new(client.clone()));

    assert_eq!(client.link(), Link::Declined);
    trail.turn_started(TurnKey::Owner, None, false, 1_000);
    trail.close().await;

    assert!(gateway.agent_batches().is_empty());
    assert!(
        trail.buffered().is_empty(),
        "the bridge stopped keeping events"
    );
}

#[tokio::test]
async fn a_client_that_is_not_connected_is_offline() {
    let auth = FakeAuth::start().await;
    let gateway = AutoGateway::start(auth.identity.clone()).await;
    let config = Config::new(&auth.url, &gateway.url, ":memory:");
    let (client, _events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();

    assert_eq!(client.link(), Link::Offline);
}
