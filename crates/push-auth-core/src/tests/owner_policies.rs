//! The owner's policies of an agent over HTTP: outgoing, inbound and files.

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};

use super::agents::call;
use super::owners::{Stub, owned};
#[tokio::test]
async fn the_owner_reads_and_sets_the_outgoing_inbound_and_files_policies() {
    super::capture_logs();
    let stub = Arc::new(Stub::default());
    let (_world, _auth, api, token, agent) = owned("governed", Arc::clone(&stub)).await;
    let token = token.as_str();
    let outgoing = format!("/v1/agents/{agent}/outgoing-policy");
    let inbound = format!("/v1/agents/{agent}/inbound-policy");
    let files = format!("/v1/agents/{agent}/files-policy");

    let (status, policy) = call(&api, "GET", &outgoing, token, json!({})).await;
    assert_eq!(
        (status, policy),
        (
            StatusCode::OK,
            json!({"requests": "ask", "chats": "ask", "groups": "off", "calls": "off",
                   "contact_requests_paused_until": null})
        )
    );
    // A subset changes those given and keeps the others.
    let (status, policy) = call(
        &api,
        "PUT",
        &outgoing,
        token,
        json!({"chats": "allowed", "calls": "ask"}),
    )
    .await;
    assert_eq!(
        (status, policy),
        (
            StatusCode::OK,
            json!({"requests": "ask", "chats": "allowed", "groups": "off", "calls": "ask",
                   "contact_requests_paused_until": null})
        )
    );
    // Nothing given changes nothing.
    let (status, policy) = call(&api, "PUT", &outgoing, token, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(policy["chats"], "allowed");
    for bad in [
        json!({"chats": "maybe"}),
        json!({"messages": "allowed"}),
        json!({"chats": 1}),
        json!(["chats"]),
    ] {
        let (status, refused) = call(&api, "PUT", &outgoing, token, bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {refused}");
        assert_eq!(refused["error"]["code"], "invalid", "{bad}");
    }

    let (status, policy) = call(&api, "GET", &inbound, token, json!({})).await;
    assert_eq!(
        (status, policy),
        (StatusCode::OK, json!({"policy": "owner_only"}))
    );
    let (status, policy) = call(
        &api,
        "PUT",
        &inbound,
        token,
        json!({"policy": "owner_agents"}),
    )
    .await;
    assert_eq!(
        (status, policy),
        (StatusCode::OK, json!({"policy": "owner_agents"}))
    );
    for bad in [
        json!({"policy": "everyone"}),
        json!({}),
        json!({"policy": "contacts", "chats": "allowed"}),
    ] {
        let (status, refused) = call(&api, "PUT", &inbound, token, bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {refused}");
        assert_eq!(refused["error"]["code"], "invalid", "{bad}");
    }
    let (status, policy) = call(&api, "GET", &files, token, json!({})).await;
    assert_eq!(
        (status, policy),
        (StatusCode::OK, json!({"policy": "owner_only"}))
    );
    let (status, policy) = call(&api, "PUT", &files, token, json!({"policy": "contacts"})).await;
    assert_eq!(
        (status, policy),
        (StatusCode::OK, json!({"policy": "contacts"}))
    );
    let (status, _) = call(&api, "PUT", &files, token, json!({"policy": "all"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Invalid bodies never reach message-svc.
    assert_eq!(
        stub.calls(),
        [
            "settings".to_owned(),
            r#"set_outgoing [None, Some("allowed"), None, Some("ask")]"#.to_owned(),
            "set_outgoing [None, None, None, None]".to_owned(),
            "settings".to_owned(),
            "set_backend owner_agents".to_owned(),
            "settings".to_owned(),
            "set_files contacts".to_owned(),
        ]
    );

    let events: Vec<Value> = super::security_events()
        .into_iter()
        .filter(|event| event["agent_id"] == agent.as_str())
        .collect();
    let named = |name: &str| -> Vec<Value> {
        events
            .iter()
            .filter(|event| event["event"] == name)
            .cloned()
            .collect()
    };
    assert_eq!(
        named("agent.outgoing_policy.read")[0]["policy"],
        "requests:ask chats:ask groups:off calls:off"
    );
    assert_eq!(
        named("agent.outgoing_policy.changed")[0]["policy"],
        "requests:ask chats:allowed groups:off calls:ask"
    );
    assert_eq!(
        named("agent.inbound_policy.read")[0]["policy"],
        "owner_only"
    );
    assert_eq!(
        named("agent.inbound_policy.changed")[0]["policy"],
        "owner_agents"
    );
    assert_eq!(named("agent.files_policy.read")[0]["policy"], "owner_only");
    assert_eq!(named("agent.files_policy.changed")[0]["policy"], "contacts");
    assert_eq!(named("agent.owner.refused").len(), 8);
}
