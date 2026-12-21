//! The owner's routes to stop an agent's chat with somebody and to allow it again (spec
//! 2026-12-21 extras §5.5), over a stub of message-svc's `AgentOwners` API.

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::agents::{call, setup};
use super::owners::{Stub, with_owners};
use crate::AuthError;
use crate::stops::AgentStopApi;

/// The stub keeps no list of its own: what is stopped follows from the calls it recorded.
#[async_trait::async_trait]
impl AgentStopApi for Stub {
    async fn stop(&self, _: Uuid, _: Uuid, peer: Uuid) -> Result<(), AuthError> {
        self.record(format!("stop {peer}"));
        if *self.owner.lock().unwrap() == Some(peer) {
            return Err(AuthError::OwnerContact);
        }
        Ok(())
    }
    async fn allow(&self, _: Uuid, _: Uuid, peer: Uuid) -> Result<(), AuthError> {
        self.record(format!("allow {peer}"));
        if *self.owner.lock().unwrap() == Some(peer) {
            return Err(AuthError::OwnerContact);
        }
        Ok(())
    }
    async fn stops(&self, _: Uuid, _: Uuid) -> Result<Vec<Uuid>, AuthError> {
        self.record("stops".into());
        let mut stopped: Vec<Uuid> = Vec::new();
        for call in self.calls() {
            let peer = |prefix: &str| call.strip_prefix(prefix).and_then(|id| id.parse().ok());
            if let Some(peer) = peer("stop ") {
                if !stopped.contains(&peer) {
                    stopped.push(peer);
                }
            } else if let Some(peer) = peer("allow ") {
                stopped.retain(|other| *other != peer);
            }
        }
        Ok(stopped)
    }
}

/// A new agent of the signed-in owner: its id.
async fn new_agent(plain: &axum::Router, token: &str, handle: &str) -> String {
    let (status, reservation) = call(
        plain,
        "POST",
        "/v1/agents",
        token,
        json!({"handle": handle, "display_name": "Atlas"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{reservation}");
    reservation["user_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_owner_stops_lists_and_allows_a_chat_again() {
    super::capture_logs();
    let (_world, auth, plain, owner) = setup().await;
    let agent = new_agent(&plain, &owner.access_token, "atlas").await;
    let (peer, other) = (Uuid::now_v7(), Uuid::now_v7());
    let stub = Arc::new(Stub::default());
    *stub.owner.lock().unwrap() = Some(owner.user_id);
    let api = with_owners(auth, Arc::clone(&stub));
    let token = owner.access_token.as_str();
    let base = format!("/v1/agents/{agent}/stops");

    let (status, listed) = call(&api, "GET", &base, token, json!({})).await;
    assert_eq!((status, listed), (StatusCode::OK, json!({"stopped": []})));
    for _ in 0..2 {
        let (status, body) = call(&api, "PUT", &format!("{base}/{peer}"), token, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    let (status, _) = call(&api, "PUT", &format!("{base}/{other}"), token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, listed) = call(&api, "GET", &base, token, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!({"stopped": [peer, other]}));
    for _ in 0..2 {
        let (status, _) = call(&api, "DELETE", &format!("{base}/{peer}"), token, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (_, listed) = call(&api, "GET", &base, token, json!({})).await;
    assert_eq!(listed, json!({"stopped": [other]}));

    // The owner's own chat with the agent cannot be stopped or allowed.
    for method in ["PUT", "DELETE"] {
        let path = format!("{base}/{}", owner.user_id);
        let (status, refused) = call(&api, method, &path, token, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method}: {refused}");
        assert_eq!(refused["error"]["code"], "owner_contact");
    }
    // Not an id: nothing is asked.
    let calls = stub.calls().len();
    let (status, refused) = call(&api, "PUT", &format!("{base}/nobody"), token, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    assert_eq!(refused["error"]["code"], "not_found");
    assert_eq!(stub.calls().len(), calls);

    let events: Vec<Value> = super::security_events()
        .into_iter()
        .filter(|event| event["agent_id"] == agent.as_str())
        .collect();
    let named = |name: &str| -> Vec<&Value> {
        events
            .iter()
            .filter(|event| event["event"] == name)
            .collect()
    };
    assert_eq!(named("agent.stops.listed").len(), 3);
    assert_eq!(named("agent.stops.listed")[1]["count"], 2);
    let stopped = named("agent.chat.stopped");
    assert_eq!(stopped.len(), 3);
    assert_eq!(stopped[0]["peer_id"], peer.to_string());
    assert_eq!(stopped[0]["user_id"], owner.user_id.to_string());
    let allowed = named("agent.chat.allowed");
    assert_eq!(allowed.len(), 2);
    assert_eq!(allowed[0]["peer_id"], peer.to_string());
    let refused = named("agent.owner.refused");
    assert_eq!(refused.len(), 3);
    assert_eq!(refused[2]["status"], 404);
}

#[tokio::test]
async fn without_message_svc_the_stop_routes_answer_unavailable() {
    let (_world, _auth, plain, owner) = setup().await;
    let agent = new_agent(&plain, &owner.access_token, "atlas").await;
    let peer = Uuid::now_v7();
    for (method, path) in [
        ("GET", format!("/v1/agents/{agent}/stops")),
        ("PUT", format!("/v1/agents/{agent}/stops/{peer}")),
        ("DELETE", format!("/v1/agents/{agent}/stops/{peer}")),
    ] {
        let (status, body) = call(&plain, method, &path, &owner.access_token, json!({})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method}: {body}");
        assert_eq!(body["error"]["code"], "unavailable");
    }
}

#[tokio::test]
async fn everyone_but_the_owner_finds_no_stop_routes() {
    let (world, auth, plain, owner) = setup().await;
    let agent = new_agent(&plain, &owner.access_token, "atlas").await;
    let stranger = super::password_user(&auth, &world.pool, "stranger", 1)
        .await
        .remove(0);
    let stub = Arc::new(Stub::default());
    let api = with_owners(auth, Arc::clone(&stub));
    let (user, unknown) = (Uuid::now_v7(), Uuid::now_v7());
    let own = |agent: &str| {
        [
            ("GET", format!("/v1/agents/{agent}/stops")),
            ("PUT", format!("/v1/agents/{agent}/stops/{user}")),
            ("DELETE", format!("/v1/agents/{agent}/stops/{user}")),
        ]
    };
    let strangers = own(&agent).map(|case| (&stranger.access_token, case));
    let unknowns = own(&unknown.to_string()).map(|case| (&owner.access_token, case));
    let bad_ids = own("not-an-id").map(|case| (&owner.access_token, case));
    for (token, (method, path)) in strangers.into_iter().chain(unknowns).chain(bad_ids) {
        let (status, answer) = call(&api, method, &path, token, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {answer}");
        assert_eq!(answer["error"]["code"], "not_found", "{method} {path}");
    }
    assert_eq!(stub.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn the_stop_routes_need_a_token_and_obey_the_owner_limit() {
    let (_world, auth, plain, owner) = setup().await;
    let agent = new_agent(&plain, &owner.access_token, "atlas").await;
    let stub = Arc::new(Stub::default());
    let api = with_owners(auth, Arc::clone(&stub));
    let peer = Uuid::now_v7();
    let routes = [
        ("GET", format!("/v1/agents/{agent}/stops")),
        ("PUT", format!("/v1/agents/{agent}/stops/{peer}")),
        ("DELETE", format!("/v1/agents/{agent}/stops/{peer}")),
    ];
    for (method, path) in &routes {
        let (status, _) = call(&api, method, path, "", json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    let token = owner.access_token.as_str();
    for _ in 0..600 {
        let (status, _) = call(&api, "GET", &routes[0].1, token, json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
    for (method, path) in &routes {
        let (status, answer) = call(&api, method, path, token, json!({})).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{method} {path}");
        assert_eq!(answer["error"]["code"], "rate_limited");
    }
    assert_eq!(
        stub.calls().len(),
        600,
        "a refused call never reaches message-svc"
    );
}

#[test]
fn an_older_message_svc_is_unavailable_not_a_missing_agent() {
    for rpc in ["StopPeer", "AllowPeer", "ListStops"] {
        let older = tonic::Status::unimplemented("");
        assert!(matches!(
            crate::owners::refused(rpc, &older),
            AuthError::Unavailable
        ));
    }
}
