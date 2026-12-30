//! The profiles of [`super::FakeAuth`]: `GET /v1/users` and `PATCH /v1/users/me`.

use std::sync::{Arc, Mutex};

use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use push_domain::{DeviceId, UserId};
use serde_json::{Value, json};

use super::{TAKEN_HANDLE, refusal};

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

fn json_id(id: &str) -> UserId {
    serde_json::from_value(json!(id)).unwrap()
}

/// The signed-in user and [`other_own_agent`] are agents of `owner`, and anyone else is a
/// person.
fn profile(id: &str, me: UserId, owner: UserId) -> Value {
    let is_other = other_own_agent().to_string() == id;
    let agent = is_other || me.to_string() == id;
    let handle = match (is_other, agent) {
        (true, _) => "other-agent",
        (false, true) => "agent",
        (false, false) => "person",
    };
    json!({
        "user_id": id,
        "handle": handle,
        "display_name": if agent { "Agent" } else { "Person" },
        "kind": if agent { "agent" } else { "user" },
        "owner_user_id": agent.then_some(owner),
    })
}

fn change(me: UserId, body: &Value) -> Response {
    if body["handle"] == TAKEN_HANDLE {
        return refusal(StatusCode::CONFLICT, "handle_taken", "this handle is taken");
    }
    Json(json!({
        "user_id": me,
        "handle": body["handle"].as_str().unwrap_or("alice"),
        "display_name": body["display_name"].as_str().unwrap_or("Alice"),
        "email": null,
    }))
    .into_response()
}
