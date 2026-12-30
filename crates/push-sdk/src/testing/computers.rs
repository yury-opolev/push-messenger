//! The routes of [`super::FakeAuth`] for a computer and its sessions.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use push_domain::{DeviceId, UserId};
use serde_json::{Value, json};

use super::refusal;

/// The id of every computer that connects.
pub const COMPUTER_ID: &str = "01941f29-7c00-7000-8000-000000000001";

/// A session whose reference is this and an error code is refused with that code.
pub const REFUSED_SESSION: &str = "refused-session-";

/// The claims of an agent-key assertion, read without checking its signature.
pub(super) fn assertion_claims(token: &str) -> Option<Value> {
    use base64::Engine;

    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn routes(identity: Arc<Mutex<(UserId, DeviceId)>>, audience: String) -> Router {
    let config = json!({ "audience": audience, "web_url": null });
    let session = move |Json(body): Json<Value>| async move {
        let claims = body["token"].as_str().and_then(assertion_claims);
        let sid = claims.as_ref().and_then(|claims| claims["sid"].as_str());
        let Some(sid) = sid else {
            return refusal(StatusCode::UNAUTHORIZED, "token_invalid", "no session");
        };
        if let Some(code) = sid.strip_prefix(REFUSED_SESSION) {
            return refusal(StatusCode::FORBIDDEN, code, "refused");
        }
        let (user, _) = *identity.lock().unwrap();
        Json(json!({
            "user_id": user,
            "registration_token": "registration",
            "expires_in_s": 300,
            "created": true,
        }))
        .into_response()
    };
    Router::new()
        .route(
            "/v1/computers/config",
            get(move || async move { Json(config) }),
        )
        .route(
            "/v1/computers",
            post(|| async {
                (
                    StatusCode::CREATED,
                    Json(json!({ "computer_id": COMPUTER_ID })),
                )
            }),
        )
        .route("/v1/computers/sessions", post(session))
}
