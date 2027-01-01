//! `/v1/devices/current/push` over HTTP, with a fake in place of message-svc.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderName, Method, StatusCode};
use serde_json::{Value, json};

use super::admin_routes::agent_token;
use super::agents::setup;
use super::templates::{Answer, send};
use super::{Offer, World, capture_logs, captured_logs, password_user, world};
use crate::api::{Api, router};
use crate::devices::{Caller, Tokens};
use crate::directory::NoDirectory;
use crate::error::AuthError;
use crate::limits::{Limits, MemoryCounter};
use crate::push_subscriptions::{
    NewPushSubscription, NoPushSubscriptions, PushState, PushSubscriptions,
};
use crate::templates::NoTemplates;

const PATH: &str = "/v1/devices/current/push";
const ENDPOINT: &str = "https://push.example/secret-part";

/// Keeps one subscription, whoever asks, and notes who asked.
#[derive(Debug, Default)]
struct Fake {
    stored: Mutex<Option<NewPushSubscription>>,
    callers: Mutex<Vec<Caller>>,
    /// A message-svc from before the choices about sessions.
    is_old: bool,
}

#[async_trait::async_trait]
impl PushSubscriptions for Fake {
    async fn get(&self, caller: Caller) -> Result<PushState, AuthError> {
        self.callers.lock().unwrap().push(caller);
        Ok(PushState {
            public_key: "public".to_owned(),
            switches: self.stored.lock().unwrap().as_ref().map(|one| one.switches),
            has_session_switches: !self.is_old,
        })
    }

    async fn put(&self, caller: Caller, new: NewPushSubscription) -> Result<Vec<u8>, AuthError> {
        self.callers.lock().unwrap().push(caller);
        *self.stored.lock().unwrap() = Some(new);
        Ok((0..32).collect())
    }

    async fn delete(&self, caller: Caller) -> Result<(), AuthError> {
        self.callers.lock().unwrap().push(caller);
        *self.stored.lock().unwrap() = None;
        Ok(())
    }
}

fn public(auth: &crate::Auth, push: Arc<dyn PushSubscriptions>) -> Router {
    router(Api {
        auth: auth.clone(),
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: Some(HeaderName::from_static("x-real-ip")),
        directory: Arc::new(NoDirectory),
        templates: Arc::new(NoTemplates),
        call_history: Arc::new(crate::calls::NoCalls),
        agent_owners: Arc::new(crate::owners::NoAgentOwners),
        push_subscriptions: push,
        turn: Arc::new(crate::turn::Turn::disabled()),
    })
}

async fn person() -> (World, Tokens) {
    let world = world(Offer::Password).await;
    let tokens = password_user(&world.auth, &world.pool, "alice", 1)
        .await
        .remove(0);
    (world, tokens)
}

fn body() -> Value {
    json!({
        "endpoint": ENDPOINT,
        "p256dh": "A".repeat(87),
        "auth": "AAAAAAAAAAAAAAAAAAAAAQ",
        "calls": true,
        "missed_calls": false,
    })
}

async fn ask(router: &Router, method: Method, token: &str, body: Option<Value>) -> Answer {
    let body = body.map(|body| ("application/json", body.to_string().into_bytes()));
    send(router, method, PATH, Some(token), &[], body).await
}

#[tokio::test]
async fn a_device_subscribes_reads_it_back_and_unsubscribes() {
    capture_logs();
    let (world, alice) = person().await;
    let fake = Arc::new(Fake::default());
    let router = public(&world.auth, fake.clone());
    let token = alice.access_token.as_str();
    let nothing = json!({
        "public_key": "public", "subscribed": false,
        "calls": false, "missed_calls": false, "messages": false,
        "session_questions": false, "session_finished": false, "session_messages": false,
    });

    let before = ask(&router, Method::GET, token, None).await;
    assert_eq!(
        (before.status, before.json()),
        (StatusCode::OK, nothing.clone())
    );

    let put = ask(&router, Method::PUT, token, Some(body())).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.json());
    assert_eq!(put.headers["cache-control"], "no-store");
    let key = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    assert_eq!(put.json(), json!({"who_key": key}));
    let mut secret = vec![0; 16];
    secret[15] = 1;
    let stored = fake.stored.lock().unwrap().clone().unwrap();
    assert_eq!(stored.endpoint, ENDPOINT);
    assert_eq!((stored.p256dh, stored.auth), (vec![0; 65], secret));

    let during = ask(&router, Method::GET, token, None).await;
    assert_eq!(
        during.json(),
        json!({
            "public_key": "public", "subscribed": true,
            "calls": true, "missed_calls": false, "messages": false,
            "session_questions": false, "session_finished": false, "session_messages": false,
        })
    );

    let deleted = ask(&router, Method::DELETE, token, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let after = ask(&router, Method::GET, token, None).await;
    assert_eq!(after.json(), nothing);

    let logs = captured_logs();
    for hidden in ["secret-part", key] {
        assert!(!logs.contains(hidden), "the log holds {hidden}");
    }
}

#[tokio::test]
async fn each_choice_about_sessions_is_passed_on_alone() {
    let (world, alice) = person().await;
    let fake = Arc::new(Fake::default());
    let router = public(&world.auth, fake.clone());
    let token = alice.access_token.as_str();
    let fields = ["session_questions", "session_finished", "session_messages"];
    for (index, field) in fields.into_iter().enumerate() {
        for value in [true, false] {
            let mut one = body();
            one[field] = json!(value);
            let put = ask(&router, Method::PUT, token, Some(one)).await;
            assert_eq!(put.status, StatusCode::OK);

            let switches = fake.stored.lock().unwrap().as_ref().unwrap().switches;
            let mut expected = [None; 3];
            expected[index] = Some(value);
            let sent = [
                switches.session_questions,
                switches.session_finished,
                switches.session_messages,
            ];
            assert_eq!(sent, expected, "{field}");
            let read = ask(&router, Method::GET, token, None).await.json();
            assert_eq!(read[field], json!(value));
        }
    }
    let mut wrong = body();
    wrong["session_messages"] = json!("yes");
    let refused = ask(&router, Method::PUT, token, Some(wrong)).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
}

/// The app hides the choices then.
#[tokio::test]
async fn an_older_message_svc_offers_no_choices_about_sessions() {
    let (world, alice) = person().await;
    let fake = Fake {
        is_old: true,
        ..Fake::default()
    };
    let router = public(&world.auth, Arc::new(fake));
    let token = alice.access_token.as_str();
    for _ in 0..2 {
        let read = ask(&router, Method::GET, token, None).await.json();
        let keys: Vec<_> = read.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "calls",
                "messages",
                "missed_calls",
                "public_key",
                "subscribed"
            ]
        );
        ask(&router, Method::PUT, token, Some(body())).await;
    }
}

#[tokio::test]
async fn the_device_is_the_one_of_the_token_whatever_the_body_says() {
    let (world, alice) = person().await;
    let fake = Arc::new(Fake::default());
    let router = public(&world.auth, fake.clone());
    let token = alice.access_token.as_str();
    let mut other = body();
    other["device_id"] = json!(uuid::Uuid::now_v7());
    other["user_id"] = json!(uuid::Uuid::now_v7());

    ask(&router, Method::PUT, token, Some(other)).await;
    ask(&router, Method::GET, token, None).await;
    ask(&router, Method::DELETE, token, None).await;

    let own = Caller {
        user_id: alice.user_id,
        device_id: alice.device_id,
    };
    assert_eq!(*fake.callers.lock().unwrap(), [own; 3]);
}

#[tokio::test]
async fn a_malformed_subscription_names_the_field_and_is_not_sent_on() {
    let (world, alice) = person().await;
    let fake = Arc::new(Fake::default());
    let router = public(&world.auth, fake.clone());
    for (key, value, field) in [
        ("p256dh", json!("not base64url!"), "p256dh"),
        ("auth", json!("AAAAAAAAAAAAAAAAAAAAAQ=="), "auth"),
        ("calls", json!("yes"), "body"),
        ("endpoint", Value::Null, "body"),
    ] {
        let mut bad = body();
        bad[key] = value;
        let answer = ask(&router, Method::PUT, &alice.access_token, Some(bad)).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{key}");
        let error = answer.json()["error"].clone();
        assert_eq!(error["code"], "invalid");
        assert!(error["message"].as_str().unwrap().starts_with(field));
    }
    assert!(fake.callers.lock().unwrap().is_empty());
}

async fn assert_not_found(router: &Router, token: &str) {
    for (method, body) in [
        (Method::GET, None),
        (Method::PUT, Some(body())),
        (Method::DELETE, None),
    ] {
        let answer = ask(router, method.clone(), token, body).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method}");
        assert_eq!(answer.json()["error"]["code"], "not_found");
    }
}

#[tokio::test]
async fn it_is_not_found_while_web_push_is_off() {
    let (world, alice) = person().await;
    let router = public(&world.auth, Arc::new(NoPushSubscriptions));

    assert_not_found(&router, &alice.access_token).await;
}

#[tokio::test]
async fn an_agent_is_refused() {
    let (_world, auth, _, owner) = setup().await;
    let agent = agent_token(&auth, &owner).await;
    let fake = Arc::new(Fake::default());
    let router = public(&auth, fake.clone());

    assert_not_found(&router, &agent.access_token).await;

    assert!(fake.callers.lock().unwrap().is_empty());
    let owners = ask(&router, Method::GET, &owner.access_token, None).await;
    assert_eq!(owners.status, StatusCode::OK);
}

#[tokio::test]
async fn it_needs_an_access_token_and_allows_240_requests_an_hour() {
    let (world, alice) = person().await;
    let router = public(&world.auth, Arc::new(Fake::default()));
    let anonymous = send(&router, Method::GET, PATH, None, &[], None).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    for _ in 0..240 {
        let answer = ask(&router, Method::GET, &alice.access_token, None).await;
        assert_eq!(answer.status, StatusCode::OK);
    }

    let refused = ask(&router, Method::PUT, &alice.access_token, Some(body())).await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers.contains_key("retry-after"));
}

/// Who has used up the renewals must still be able to turn the notifications off.
#[tokio::test]
async fn unsubscribing_has_a_limit_of_its_own() {
    let (world, alice) = person().await;
    let router = public(&world.auth, Arc::new(Fake::default()));
    let token = alice.access_token.as_str();
    let mut last = StatusCode::OK;
    for _ in 0..241 {
        last = ask(&router, Method::PUT, token, Some(body())).await.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);

    let deleted = ask(&router, Method::DELETE, token, None).await;

    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
}

/// After sign-out the token of the device is refused before message-svc is asked.
#[tokio::test]
async fn a_revoked_device_is_refused() {
    let (world, alice) = person().await;
    let fake = Arc::new(Fake::default());
    let router = public(&world.auth, fake.clone());
    let own = Caller {
        user_id: alice.user_id,
        device_id: alice.device_id,
    };
    world.auth.revoke_device(own, own.device_id).await.unwrap();

    let answer = ask(&router, Method::PUT, &alice.access_token, Some(body())).await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert!(fake.callers.lock().unwrap().is_empty());
}
