//! The operator routes that make admins and invitations (spec 2026-12-18 invitations and
//! admins, 7.4), and `is_admin` on the caller's own profile, against a real PostgreSQL
//! (Docker must be running).

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderName, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin::admin_call;
use super::agents::call;
use super::{
    Offer, World, capture_logs, captured_logs, entra_user, security_events, world,
    world_with_policy,
};
use crate::admin::{AdminApi, OPERATOR_PATHS, admin_router};
use crate::api::{Api, router};
use crate::entra::EntraIdentity;
use crate::entra::testing::TENANT;
use crate::external::NewAccount;
use crate::limits::{Limits, MemoryCounter};
use crate::{AuthError, Directory, JoinPolicy, Principal, Tokens};

pub(super) const TOKEN: &str = "operator-token-of-the-account-tests-0123456789";
const FLAG: &str = "/v1/admin/users/admin";
const INVITATIONS: &str = "/v1/admin/operator-invitations";

pub(super) fn operator(world: &World) -> Router {
    admin_router(AdminApi::new(
        world.auth.clone(),
        Limits::new(Arc::new(MemoryCounter::default())),
        TOKEN,
    ))
}

/// One call with the operator token.
pub(super) async fn operate(
    router: &Router,
    method: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    admin_call(router, Some(TOKEN), method, uri, body).await
}

/// A person's handle, as `GET /v1/users/me` says it.
pub(super) async fn handle_of(world: &World, person: &Tokens) -> String {
    let (_, profile) = call(
        &world.router,
        "GET",
        "/v1/users/me",
        &person.access_token,
        json!({}),
    )
    .await;
    profile["handle"].as_str().unwrap().to_owned()
}

/// An active agent `helper_bot` of `owner`.
pub(super) async fn agent_of(world: &World, owner: Uuid) -> Uuid {
    let agent = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account \
         (user_id, handle, display_name, kind, owner_user_id, email_verified_at) \
         VALUES ($1, 'helper_bot', 'Helper', 'agent', $2, now())",
    )
    .bind(agent)
    .bind(owner)
    .execute(&world.pool)
    .await
    .unwrap();
    agent
}

/// Somebody who never signed in before.
fn newcomer() -> Principal {
    EntraIdentity {
        tenant_id: TENANT.parse().unwrap(),
        object_id: Uuid::now_v7(),
        name: Some("Nadia".to_owned()),
        email: None,
    }
    .principal(serde_json::Map::new())
}

/// message-svc's answer, fixed: every caller may see every user asked for.
#[derive(Debug)]
struct Everyone;

#[async_trait::async_trait]
impl Directory for Everyone {
    async fn visible_users(
        &self,
        _caller: Uuid,
        candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, AuthError> {
        Ok(candidates.to_vec())
    }
}

/// The public API, where every user can be seen.
pub(super) fn public_api(world: &World) -> Router {
    router(Api {
        auth: world.auth.clone(),
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: Some(HeaderName::from_static("x-real-ip")),
        directory: Arc::new(Everyone),
        templates: Arc::new(crate::templates::NoTemplates),
        call_history: Arc::new(crate::calls::NoCalls),
        agent_owners: Arc::new(crate::owners::NoAgentOwners),
        push_subscriptions: Arc::new(crate::NoPushSubscriptions),
        turn: Arc::new(crate::turn::Turn::disabled()),
    })
}

#[tokio::test]
async fn the_admin_flag_needs_the_token() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let routes = [
        ("POST", FLAG, json!({"handle": "nadia", "is_admin": true})),
        ("GET", "/v1/admin/users/admin?handle=nadia", json!({})),
        ("POST", INVITATIONS, json!({})),
    ];
    for (method, uri, body) in routes {
        for bearer in [None, Some("a-wrong-token")] {
            let (status, _) = admin_call(&router, bearer, method, uri, body.clone()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        }
    }
}

#[tokio::test]
async fn every_operator_path_is_served() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    for path in OPERATOR_PATHS {
        let uri = path.replace("{template}", "any");
        let (status, _) = admin_call(&router, None, "POST", &uri, json!({})).await;
        assert!(
            status == StatusCode::UNAUTHORIZED || status == StatusCode::METHOD_NOT_ALLOWED,
            "{uri} answered {status}"
        );
    }
}

#[tokio::test]
async fn the_operator_sets_shows_and_clears_the_flag_by_handle_and_id() {
    capture_logs();
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    let handle = handle_of(&world, &person).await;
    let user_id = person.user_id;

    let (status, answer) = operate(
        &router,
        "GET",
        &format!("{FLAG}?handle={handle}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"user_id": user_id, "handle": handle, "is_admin": false})
    );

    let (status, answer) = operate(
        &router,
        "POST",
        FLAG,
        json!({"handle": handle, "is_admin": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"user_id": user_id, "handle": handle, "is_admin": true})
    );
    let event = security_events()
        .into_iter()
        .find(|event| {
            event["event"] == "auth.admin.admin_flag_changed"
                && event["user_id"] == user_id.to_string()
        })
        .expect("the change is audited");
    assert_eq!(event["actor"], "admin_token");
    assert_eq!(event["old_value"], "false");
    assert_eq!(event["new_value"], "true");
    assert_eq!(event["selector"], "handle");

    let (_, answer) = operate(
        &router,
        "GET",
        &format!("{FLAG}?user_id={user_id}"),
        json!({}),
    )
    .await;
    assert_eq!(answer["is_admin"], true);

    let (status, answer) = operate(
        &router,
        "POST",
        FLAG,
        json!({"user_id": user_id, "is_admin": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["is_admin"], false);
    assert!(security_events().iter().any(|event| {
        event["event"] == "auth.admin.admin_flag_changed"
            && event["user_id"] == user_id.to_string()
            && event["selector"] == "user_id"
            && event["old_value"] == "true"
            && event["new_value"] == "false"
    }));
    assert!(!captured_logs().contains(TOKEN));
}

#[tokio::test]
async fn an_agent_cannot_be_made_admin() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let owner = entra_user(&world.auth, Uuid::now_v7()).await;
    let agent = agent_of(&world, owner.user_id).await;
    let (status, answer) = operate(
        &router,
        "POST",
        FLAG,
        json!({"user_id": agent, "is_admin": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid");
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("only a person can be an admin"),
        "{answer}"
    );
    let stored: bool =
        sqlx::query_scalar("SELECT is_admin FROM auth.user_account WHERE user_id = $1")
            .bind(agent)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(!stored);
}

#[tokio::test]
async fn an_app_account_cannot_be_made_admin() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    for provider in ["entra-app", "agent-key"] {
        let app = entra_user(&world.auth, Uuid::now_v7()).await;
        // Fixture only: a linked-only app account still says `kind = 'user'`.
        sqlx::query("UPDATE auth.external_identity SET provider = $2 WHERE user_id = $1")
            .bind(app.user_id)
            .bind(provider)
            .execute(&world.pool)
            .await
            .unwrap();
        let (status, answer) = operate(
            &router,
            "POST",
            FLAG,
            json!({"user_id": app.user_id, "is_admin": true}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{provider} {answer}");
        assert_eq!(answer["error"]["code"], "invalid");
        assert!(
            answer["error"]["message"]
                .as_str()
                .unwrap()
                .contains("only a person can be an admin"),
            "{answer}"
        );
        let stored: bool =
            sqlx::query_scalar("SELECT is_admin FROM auth.user_account WHERE user_id = $1")
                .bind(app.user_id)
                .fetch_one(&world.pool)
                .await
                .unwrap();
        assert!(!stored, "{provider}");
    }
}

#[tokio::test]
async fn two_selectors_or_none_are_invalid() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    let handle = handle_of(&world, &person).await;
    let bodies = [
        json!({"is_admin": true}),
        json!({"user_id": person.user_id, "handle": handle, "is_admin": true}),
        json!({"handle": handle}),
        json!({"handle": handle, "is_admin": "yes"}),
        json!({"handle": handle, "is_admin": true, "extra": 1}),
    ];
    for body in bodies {
        let (status, answer) = operate(&router, "POST", FLAG, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} {answer}");
        assert_eq!(answer["error"]["code"], "invalid");
    }
    let queries = [
        FLAG.to_owned(),
        format!("{FLAG}?user_id={}&handle={handle}", person.user_id),
    ];
    for uri in queries {
        let (status, answer) = operate(&router, "GET", &uri, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {answer}");
    }
}

#[tokio::test]
async fn an_unknown_handle_is_user_not_found() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    let (status, answer) = operate(
        &router,
        "POST",
        FLAG,
        json!({"handle": "nobody_here", "is_admin": true}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "user_not_found");
    let (status, _) = operate(
        &router,
        "GET",
        &format!("{FLAG}?handle=nobody_here"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_operator_invitation_has_no_creator_and_lets_a_person_join() {
    capture_logs();
    let world = world_with_policy(Offer::Entra, JoinPolicy::Invite).await;
    let router = operator(&world);
    let (status, answer) = operate(
        &router,
        "POST",
        INVITATIONS,
        json!({"note": "first admin", "lifetime_hours": 24}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let code = answer["code"].as_str().unwrap().to_owned();
    let invitation_id: Uuid = answer["invitation_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(code.len(), 43);
    assert!(answer["expires_at"].is_string());

    let listed = world
        .auth
        .list_invitations()
        .await
        .unwrap()
        .remove(0)
        .to_json();
    assert_eq!(listed["invitation_id"], invitation_id.to_string());
    assert_eq!(listed["note"], "first admin");
    assert_eq!(listed["created_by"], Value::Null);

    assert!(security_events().iter().any(|event| {
        event["event"] == "auth.admin.invitation_created"
            && event["invitation_id"] == invitation_id.to_string()
            && event["actor"] == "admin_token"
    }));
    assert!(!captured_logs().contains(&code), "the code reached a log");

    let account = NewAccount {
        handle: None,
        invitation_code: Some(&code),
    };
    let principal = newcomer();
    let joined = world.auth.join_external(&principal, account).await.unwrap();
    let row = world.stored(invitation_id).await;
    assert_eq!(row["used_by"], joined.user_id.to_string());
}

#[tokio::test]
async fn an_operator_invitation_refuses_a_bad_body() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    for body in [
        json!({"lifetime_hours": 0}),
        json!({"lifetime_hours": 721}),
        json!({"note": ""}),
        json!({"colour": "red"}),
    ] {
        let (status, answer) = operate(&router, "POST", INVITATIONS, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} {answer}");
    }
    assert!(world.auth.list_invitations().await.unwrap().is_empty());
}

#[tokio::test]
async fn users_me_carries_is_admin_and_users_does_not() {
    let world = world(Offer::Entra).await;
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    let me = |_: ()| {
        call(
            &world.router,
            "GET",
            "/v1/users/me",
            &person.access_token,
            json!({}),
        )
    };
    let (status, profile) = me(()).await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    assert_eq!(profile["is_admin"], false);

    world
        .auth
        .set_admin_flag(person.user_id, true)
        .await
        .unwrap();
    let (_, profile) = me(()).await;
    assert_eq!(profile["is_admin"], true);

    let uri = format!("/v1/users?ids={}", person.user_id);
    let (status, listed) = call(
        &public_api(&world),
        "GET",
        &uri,
        &person.access_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["users"][0]["user_id"], person.user_id.to_string());
    assert!(!listed.to_string().contains("is_admin"), "{listed}");
}
