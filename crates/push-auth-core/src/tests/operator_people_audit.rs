//! Every operator route for people leaves exactly one audit line with its own fields
//! (spec 2026-12-18 invitations and admins, 7.4 and 7.4a), and the routes that read a body
//! refuse one that is not JSON. The lines are read from the log buffer of the whole
//! test binary, so each test looks only for the ids it made.

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;
use uuid::Uuid;

use super::operator_accounts::{TOKEN, agent_of, handle_of, operate, operator};
use super::{
    Offer, World, capture_logs, captured_logs, entra_user, security_events, world,
    world_with_policy,
};
use crate::{JoinPolicy, Tokens};

const ADMIN: &str = "/v1/admin/users/admin";
const DISABLE: &str = "/v1/admin/users/disable";
const ENABLE: &str = "/v1/admin/users/enable";
const DELETE_AGENT: &str = "/v1/admin/users/delete-agent";
const INVITATIONS: &str = "/v1/admin/operator-invitations";

/// A call with the operator token whose body is sent as it is, JSON or not.
async fn send_raw(router: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(body.to_owned()))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 9], 40000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The one security line named `event` that has `key` equal to `id`.
fn only_line(event: &str, key: &str, id: Uuid) -> Value {
    let found: Vec<Value> = security_events()
        .into_iter()
        .filter(|line| line["event"] == event && line[key] == id.to_string())
        .collect();
    assert_eq!(found.len(), 1, "{event} of {id}: {found:?}");
    found[0].clone()
}

/// Every line of `event` of `user`, oldest first.
fn lines_of(event: &str, user: Uuid) -> Vec<Value> {
    security_events()
        .into_iter()
        .filter(|line| line["event"] == event && line["user_id"] == user.to_string())
        .collect()
}

/// What every operator line says about who did it and from where.
fn assert_operator_line(line: &Value, selector: Option<&str>) {
    assert_eq!(line["actor"], "admin_token", "{line}");
    assert_eq!(line["ip"], "10.0.0.9", "{line}");
    if let Some(kind) = selector {
        assert_eq!(line["selector"], kind, "{line}");
    }
}

/// A signed-in person and the operator router over their world.
async fn person() -> (World, Router, Tokens) {
    capture_logs();
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    (world, router, person)
}

/// The operator router of a world where joining needs an invitation, the only one where
/// invitations exist.
async fn invite_only_operator() -> (World, Router) {
    capture_logs();
    let world = world_with_policy(Offer::Entra, JoinPolicy::Invite).await;
    let router = operator(&world);
    (world, router)
}

#[tokio::test]
async fn setting_the_admin_flag_leaves_one_line_with_the_old_and_new_value() {
    let (world, router, person) = person().await;
    let handle = handle_of(&world, &person).await;
    let id = person.user_id;
    let (status, _) = operate(
        &router,
        "POST",
        ADMIN,
        json!({"handle": handle, "is_admin": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let line = only_line("auth.admin.admin_flag_changed", "user_id", id);
    assert_operator_line(&line, Some("handle"));
    assert_eq!(
        (&line["old_value"], &line["new_value"]),
        (&json!("false"), &json!("true"))
    );

    let (status, _) = operate(
        &router,
        "POST",
        ADMIN,
        json!({"user_id": id, "is_admin": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let lines = lines_of("auth.admin.admin_flag_changed", id);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_operator_line(&lines[1], Some("user_id"));
    assert_eq!(
        (&lines[1]["old_value"], &lines[1]["new_value"]),
        (&json!("true"), &json!("false"))
    );
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn reading_the_admin_flag_leaves_one_line() {
    let (world, router, person) = person().await;
    let handle = handle_of(&world, &person).await;
    let id = person.user_id;
    let (status, answer) = operate(
        &router,
        "GET",
        &format!("{ADMIN}?handle={handle}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let line = only_line("auth.admin.admin_flag_read", "user_id", id);
    assert_operator_line(&line, Some("handle"));
    assert!(
        line.get("old_value").is_none() && line.get("new_value").is_none(),
        "{line}"
    );
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn disabling_a_person_leaves_one_line_with_what_it_ended() {
    let (world, router, person) = person().await;
    let id = person.user_id;
    // `invitation_by` makes the person an admin, so the line says the flag was cleared.
    world.invitation_by(Some(id)).await;
    world.invitation_by(Some(id)).await;
    let (status, answer) = operate(&router, "POST", DISABLE, json!({"user_id": id})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["devices_revoked"], 1, "{answer}");
    let line = only_line("auth.admin.user_disabled", "user_id", id);
    assert_operator_line(&line, Some("user_id"));
    assert_eq!(line["devices_revoked"], 1, "{line}");
    assert_eq!(line["admin_flag_cleared"], true, "{line}");
    assert_eq!(line["invitations_revoked"], 2, "{line}");
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn enabling_a_person_leaves_one_line() {
    let (world, router, person) = person().await;
    let handle = handle_of(&world, &person).await;
    let id = person.user_id;
    let (status, _) = operate(&router, "POST", DISABLE, json!({"user_id": id})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = operate(&router, "POST", ENABLE, json!({"handle": handle})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let line = only_line("auth.admin.user_enabled", "user_id", id);
    assert_operator_line(&line, Some("handle"));
    assert_eq!(lines_of("auth.admin.user_disabled", id).len(), 1);
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn deleting_an_agent_leaves_one_line_with_its_owner() {
    let (world, router, owner) = person().await;
    let agent = agent_of(&world, owner.user_id).await;
    let (status, answer) = operate(&router, "POST", DELETE_AGENT, json!({"user_id": agent})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let line = only_line("auth.admin.agent_deleted", "user_id", agent);
    assert_operator_line(&line, Some("user_id"));
    assert_eq!(line["owner_user_id"], owner.user_id.to_string(), "{line}");
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn an_operator_invitation_leaves_one_line_without_its_code() {
    let (_world, router) = invite_only_operator().await;
    let (status, answer) = operate(
        &router,
        "POST",
        INVITATIONS,
        json!({"note": "for a friend"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let id: Uuid = answer["invitation_id"].as_str().unwrap().parse().unwrap();
    let code = answer["code"].as_str().unwrap();
    let line = only_line("auth.admin.invitation_created", "invitation_id", id);
    assert_operator_line(&line, None);
    assert!(
        line.get("user_id").is_none(),
        "an operator invitation has no creator: {line}"
    );
    assert!(!captured_logs().contains(code), "the code reached a log");
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn an_empty_body_makes_an_invitation_with_the_default_lifetime() {
    let (_world, router) = invite_only_operator().await;
    let before = Utc::now();
    let (status, answer) = send_raw(&router, "POST", INVITATIONS, "").await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let expires: DateTime<Utc> = answer["expires_at"].as_str().unwrap().parse().unwrap();
    let hours = crate::invitations::DEFAULT_LIFETIME_HOURS.into();
    let expected = before + Duration::hours(hours);
    assert!(
        (expires - expected).abs() < Duration::minutes(5),
        "{expires} {expected}"
    );
    let id: Uuid = answer["invitation_id"].as_str().unwrap().parse().unwrap();
    only_line("auth.admin.invitation_created", "invitation_id", id);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_invalid_on_every_route_that_reads_one() {
    let (_, router, _) = person().await;
    let admin = "expected a user selector and is_admin";
    let invitation = "expected a JSON object with only note and lifetime_hours";
    let selector = "expected exactly one of user_id, handle, entra or external";
    for (uri, body, message) in [
        (ADMIN, "is_admin=true", admin),
        (ADMIN, "{\"is_admin\": tru", admin),
        (INVITATIONS, "note=hello", invitation),
        (INVITATIONS, "{\"note\": ", invitation),
        (DELETE_AGENT, "user_id=1", selector),
        (DELETE_AGENT, "{\"user_id\": ", selector),
    ] {
        let (status, answer) = send_raw(&router, "POST", uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {body}: {answer}");
        assert_eq!(answer["error"]["code"], "invalid", "{uri} {body}");
        assert!(
            answer["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message),
            "{uri} {body}: {answer}"
        );
    }
}
