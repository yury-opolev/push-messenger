//! The sign-in and account calls of `AuthApi`, against a small server that records what it
//! was asked and answers as auth-svc does.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::{AuthApi, Platform};
use push_domain::{DeviceId, UserId};

type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn answer(State(seen): State<Seen>, method: Method, uri: Uri, body: Bytes) -> Response {
    let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = uri.path().to_owned();
    seen.lock()
        .unwrap()
        .push((method.to_string(), path.clone(), sent.clone()));
    let tokens = json!({
        "user_id": Uuid::nil(), "device_id": Uuid::nil(), "access_token": "access",
        "expires_in_s": 900, "refresh_token": "refresh",
    });
    let profile = json!({"user_id": Uuid::nil(), "handle": "bob", "display_name": "Bob"});
    match (method.as_str(), path.as_str()) {
        ("POST", "/v1/auth/signup" | "/v1/auth/verify/resend" | "/v1/auth/password/forgot")
        | ("DELETE", _) => StatusCode::ACCEPTED.into_response(),
        ("POST", "/v1/auth/login" | "/v1/auth/entra" | "/v1/auth/agent-key")
            if sent.get("device_id").is_none() =>
        {
            axum::Json(json!({"registration_token": "registration"})).into_response()
        }
        ("POST", _) => axum::Json(tokens).into_response(),
        ("GET", "/v1/devices") => axum::Json(json!({"devices": [{
            "device_id": Uuid::nil(), "name": "laptop", "platform": "desktop",
            "created_at": "2026-01-01T00:00:00Z", "last_seen_at": null, "current": true,
        }]}))
        .into_response(),
        ("GET", "/v1/users") => axum::Json(json!({"users": [profile]})).into_response(),
        _ => axum::Json(profile).into_response(),
    }
}

async fn api() -> (AuthApi, Seen) {
    let seen = Seen::default();
    let router = Router::new().fallback(answer).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (
        AuthApi::new(&format!("http://{address}"), None).unwrap(),
        seen,
    )
}

fn last(seen: &Seen) -> (String, String, Value) {
    seen.lock().unwrap().last().cloned().unwrap()
}

#[tokio::test]
async fn account_mails_are_asked_for_by_their_routes() {
    let (api, seen) = api().await;
    api.sign_up("a@example.com", "pw", "bob", "Bob")
        .await
        .unwrap();
    let (method, path, body) = last(&seen);
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("POST", "/v1/auth/signup")
    );
    assert_eq!(body["handle"], "bob");
    api.resend_verification("a@example.com").await.unwrap();
    assert_eq!(last(&seen).1, "/v1/auth/verify/resend");
    api.forgot_password("a@example.com").await.unwrap();
    assert_eq!(last(&seen).1, "/v1/auth/password/forgot");
}

#[tokio::test]
async fn each_sign_in_gives_a_registration_token_or_tokens() {
    let (api, seen) = api().await;
    let device = DeviceId(Uuid::nil());
    assert_eq!(
        api.login("a@example.com", "pw").await.unwrap(),
        "registration"
    );
    assert_eq!(api.entra("jwt", Some("bob")).await.unwrap(), "registration");
    assert_eq!(
        api.agent_key("assertion", Some("code")).await.unwrap(),
        "registration"
    );
    assert_eq!(
        api.agent_key("assertion", None).await.unwrap(),
        "registration"
    );
    assert!(last(&seen).2.get("enrollment_code").is_none());
    for tokens in [
        api.login_device("a@example.com", "pw", device)
            .await
            .unwrap(),
        api.entra_device("jwt", None, device).await.unwrap(),
        api.agent_key_device("assertion", device).await.unwrap(),
    ] {
        assert_eq!(tokens.access_token, "access");
    }
    assert_eq!(last(&seen).1, "/v1/auth/agent-key");
}

#[tokio::test]
async fn a_device_is_registered_listed_and_revoked() {
    let (api, seen) = api().await;
    for platform in [
        Platform::Ios,
        Platform::Android,
        Platform::Web,
        Platform::Desktop,
        Platform::Other,
    ] {
        let tokens = api
            .register_device("registration", Uuid::nil(), "laptop", platform)
            .await
            .unwrap();
        assert_eq!(tokens.refresh_token, "refresh");
        assert_eq!(last(&seen).2["platform"], platform.as_str());
    }
    let devices = api.devices("access").await.unwrap();
    assert_eq!(devices.len(), 1);
    assert!(devices[0].current);
    assert_eq!(devices[0].last_seen_at, None);
    api.revoke_device("access", DeviceId(Uuid::nil()))
        .await
        .unwrap();
    let (method, path, _) = last(&seen);
    assert_eq!(method, "DELETE");
    assert!(path.starts_with("/v1/devices/"));
}

#[tokio::test]
async fn profiles_are_read_and_changed() {
    let (api, seen) = api().await;
    let profiles = api
        .profiles("access", &[UserId(Uuid::nil())])
        .await
        .unwrap();
    assert_eq!(profiles[0].handle, "bob");
    assert_eq!(profiles[0].kind, "user");
    assert_eq!(
        api.lookup("access", "bob").await.unwrap().display_name,
        "Bob"
    );
    let changed = api
        .update_profile("access", Some("Bobby"), None)
        .await
        .unwrap();
    assert_eq!(changed.handle, "bob");
    let (method, _, body) = last(&seen);
    assert_eq!(method, "PATCH");
    assert_eq!(body, json!({"display_name": "Bobby"}));
    api.update_profile("access", None, Some("bobby"))
        .await
        .unwrap();
    assert_eq!(last(&seen).2, json!({"handle": "bobby"}));
}
