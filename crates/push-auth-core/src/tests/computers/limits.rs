//! The limits of the routes that a computer calls: one for the address, and a lower one for each
//! connected computer.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::http::{HeaderName, StatusCode};
use serde_json::Value;

use super::super::agent_key::router_with;
use super::super::agents::call_from;
use super::*;
use crate::limits::{Action, Counter, Limit, Limits, MemoryCounter, Outcome};

/// Every limit is a hundredth of the real one, so the test makes few requests.
#[derive(Default)]
struct Hundredth(MemoryCounter);

#[async_trait]
impl Counter for Hundredth {
    async fn hit(&self, key: &str, limit: Limit) -> Result<Outcome, String> {
        let max = limit.max / 100;
        self.0.hit(key, Limit { max, ..limit }).await
    }
}

fn hundredth(action: Action) -> u32 {
    action.limits()[0].1.max / 100
}

fn small_router(auth: &Auth) -> Router {
    let limits = Limits::new(Arc::new(Hundredth::default()));
    router_with(auth, limits, Some(HeaderName::from_static("x-real-ip")))
}

/// Calls the route from the one address that all share.
async fn post(router: &Router, path: &str, body: Value) -> (StatusCode, Value) {
    call_from(router, "POST", path, "", body, Some("198.51.100.7")).await
}

async fn open(router: &Router, key: &TestKey) -> StatusCode {
    let token = session_note(key, "0123456789abcdef");
    let body = json!({"token": token, "display_name": "Fix"});
    post(router, "/v1/computers/sessions", body).await.0
}

#[tokio::test]
async fn a_looping_computer_meets_its_own_limit_and_another_one_goes_on() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let (looping, other) = (TestKey::generate(), TestKey::generate());
    for key in [&looping, &other] {
        connect(&auth, key, &grant(&auth, owner, key).await)
            .await
            .unwrap();
    }
    let router = small_router(&auth);
    let own = hundredth(Action::CONNECTED_COMPUTER);
    for call in 0..own {
        let status = open(&router, &looping).await;
        assert!(status.is_success(), "call {call}: {status}");
    }
    assert_eq!(open(&router, &looping).await, StatusCode::TOO_MANY_REQUESTS);
    assert!(open(&router, &other).await.is_success());

    // Disconnecting counts for the same computer. A code and a question about the approval need no
    // connected computer, so they count for the address only.
    let connect = json!({"token": note(&looping, "connect"), "code": "c", "verifier": "v"});
    let (status, _) = post(&router, "/v1/computers", connect).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let question = json!({"token": note(&looping, "status")});
    let (status, _) = post(&router, "/v1/computers/status", question).await;
    assert_eq!(status, StatusCode::OK);
    let leave = json!({"token": note(&looping, "disconnect")});
    let (status, _) = post(&router, "/v1/computers/disconnect", leave).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn the_list_of_sessions_counts_for_the_computer_too() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    connect(&auth, &key, &grant(&auth, owner, &key).await)
        .await
        .unwrap();
    let token = session_note(&key, "0123456789abcdef");
    let agent = auth.open_session(&token, "Fix").await.unwrap();
    let registration = &agent.registration.token;
    let device = auth.register_device(registration, Uuid::now_v7(), "Session", "other");
    let access = device.await.unwrap().access_token;
    let router = small_router(&auth);
    let list = async || {
        let path = "/v1/computers/sessions";
        call_from(&router, "GET", path, &access, Value::Null, None)
            .await
            .0
    };
    for _ in 0..hundredth(Action::CONNECTED_COMPUTER) {
        assert_eq!(list().await, StatusCode::OK);
    }
    assert_eq!(list().await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn many_new_keys_from_one_address_meet_the_limit_of_the_address() {
    let (_world, auth) = computer_world().await;
    let router = small_router(&auth);
    let most = hundredth(Action::COMPUTER_KEY);
    assert!(most > 10 * hundredth(Action::CONNECTED_COMPUTER));
    for call in 0..most {
        let status = open(&router, &TestKey::generate()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "call {call}");
    }
    let one_more = open(&router, &TestKey::generate()).await;
    assert_eq!(one_more, StatusCode::TOO_MANY_REQUESTS);
}
