//! The profiles of [`super::FakeAuth`]: `GET /v1/users` and `PATCH /v1/users/me`.

use std::sync::{Arc, Mutex};

use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use push_domain::{DeviceId, UserId};
use serde_json::{Value, json};

use super::{TAKEN_HANDLE, computers::COMPUTER_ID, refusal};

/// The display name that is refused with `invalid`.
pub const REFUSED_NAME: &str = "refused name";

/// The display names that each user gave itself, in order.
static NAMES: Mutex<Vec<(UserId, String)>> = Mutex::new(Vec::new());

/// The display names that `user` gave itself, in order.
pub fn names_of(user: UserId) -> Vec<String> {
    let names = NAMES.lock().unwrap();
    let own = names.iter().filter(|(whose, _)| *whose == user);
    own.map(|(_, name)| name.clone()).collect()
}

pub(super) fn routes(identity: Arc<Mutex<(UserId, DeviceId)>>) -> Router {
    let (me, owner) = (identity.clone(), owner());
    let listed = move |Query(query): Query<Vec<(String, String)>>| async move {
        let me = me.lock().unwrap().0;
        let ids = query.iter().filter(|(name, _)| name == "ids");
        let users: Vec<Value> = ids
            .flat_map(|(_, ids)| ids.split(','))
            .map(|id| profile(id, me, owner))
            .collect();
        Json(json!({ "users": users }))
    };
    let changed = move |Json(body): Json<Value>| async move {
        let me = identity.lock().unwrap().0;
        change(me, &body)
    };
    Router::new()
        .route("/v1/users", get(listed))
        .route("/v1/users/me", patch(changed))
}

/// The signed-in agent's owner.
pub fn owner() -> UserId {
    json_id("00000000-0000-4000-8000-0000000000a1")
}

/// Another agent of the signed-in agent's owner.
pub fn other_own_agent() -> UserId {
    json_id("00000000-0000-4000-8000-0000000000a9")
}

/// The agent of another session of the same owner.
pub fn other_session() -> UserId {
    json_id("00000000-0000-4000-8000-0000000000a7")
}

fn json_id(id: &str) -> UserId {
    serde_json::from_value(json!(id)).unwrap()
}

/// The signed-in user, [`other_own_agent`] and [`other_session`] are agents of `owner`, and
/// anyone else is a person.
fn profile(id: &str, me: UserId, owner: UserId) -> Value {
    let is_session = other_session().to_string() == id;
    let (handle, name) = match id {
        _ if is_session => ("s-other", "Other session"),
        _ if other_own_agent().to_string() == id => ("other-agent", "Agent"),
        _ if me.to_string() == id => ("agent", "Agent"),
        _ => ("person", "Person"),
    };
    let is_agent = handle != "person";
    json!({
        "user_id": id,
        "handle": handle,
        "display_name": name,
        "kind": if is_agent { "agent" } else { "user" },
        "owner_user_id": is_agent.then_some(owner),
        "computer_id": is_session.then_some(COMPUTER_ID),
        "computer_connected": is_session,
        "computer_connected_since": is_session.then_some("2026-01-01T00:00:00+00:00"),
    })
}

fn change(me: UserId, body: &Value) -> Response {
    if body["handle"] == TAKEN_HANDLE {
        return refusal(StatusCode::CONFLICT, "handle_taken", "this handle is taken");
    }
    if body["display_name"] == REFUSED_NAME {
        return refusal(StatusCode::BAD_REQUEST, "invalid", "use another name");
    }
    if let Some(name) = body["display_name"].as_str() {
        NAMES.lock().unwrap().push((me, name.to_owned()));
    }
    Json(json!({
        "user_id": me,
        "handle": body["handle"].as_str().unwrap_or("alice"),
        "display_name": body["display_name"].as_str().unwrap_or("Alice"),
        "email": null,
    }))
    .into_response()
}
