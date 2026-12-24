//! The admin gate, the invitation routes and the agent list on the public listener (spec
//! 2026-12-18 invitations and admins, 7.5 and 7.8), against a real PostgreSQL (Docker must
//! be running): everyone but an enabled, verified human admin gets the 404 of a missing
//! thing.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use super::agents::{call, caller, principal, setup};
use super::{capture_logs, captured_logs, entra_user, password_user, security_events};
use crate::admin_view::{PUBLIC_ADMIN_PATHS, admin_of};
use crate::api::Api;
use crate::audit::OwnerAudit;
use crate::limits::{Action, Limits, MemoryCounter};
use crate::{Auth, AuthError, Tokens};

const INVITATIONS: &str = "/v1/admin/invitations";
const AGENTS: &str = "/v1/admin/agents";
const AGENT: &str = "/v1/admin/agents/{agent_id}";
const REVOKE: &str = "/v1/admin/invitations/{invitation_id}/revoke";
const CONVERSATIONS: &str = "/v1/admin/agents/{agent_id}/conversations";
const MESSAGES: &str = "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages";
const ATTACHMENT: &str = "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link";
const CALLS: &str = "/v1/admin/agents/{agent_id}/calls";

/// An enabled, verified admin with a device.
pub(super) async fn admin(auth: &Auth) -> Tokens {
    let person = entra_user(auth, Uuid::now_v7()).await;
    auth.set_admin_flag(person.user_id, true).await.unwrap();
    person
}

/// An admin with an email and a password, the only kind whose email can be unverified.
async fn password_admin(auth: &Auth, pool: &PgPool) -> Tokens {
    let person = password_user(auth, pool, "boss", 1).await.remove(0);
    auth.set_admin_flag(person.user_id, true).await.unwrap();
    person
}

/// The token of an enrolled agent of `owner`, through the real flow.
pub(super) async fn agent_token(auth: &Auth, owner: &Tokens) -> Tokens {
    let reserved = auth
        .reserve_agent(caller(owner), "token_agent", "Token agent")
        .await
        .unwrap();
    let app = principal(Uuid::new_v4());
    let enrolled = auth
        .enroll_agent(&app, &reserved.enrollment_code)
        .await
        .unwrap();
    auth.register_device(
        &enrolled.registration.token,
        Uuid::now_v7(),
        "Agent",
        "other",
    )
    .await
    .unwrap()
}

/// An agent of `owner` made by SQL: enrolled (verified) or pending, enabled or deleted.
pub(super) async fn insert_agent(
    pool: &PgPool,
    owner: Uuid,
    handle: &str,
    is_enrolled: bool,
    is_deleted: bool,
) -> Uuid {
    let agent = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account \
         (user_id, handle, display_name, kind, owner_user_id, email_verified_at, disabled_at) \
         VALUES ($1, $2, $3, 'agent', $4, CASE WHEN $5 THEN now() END, CASE WHEN $6 THEN now() END)",
    )
    .bind(agent)
    .bind(handle)
    .bind(format!("Name of {handle}"))
    .bind(owner)
    .bind(is_enrolled)
    .bind(is_deleted)
    .execute(pool)
    .await
    .unwrap();
    agent
}

/// What an answer shows a caller: the status, two headers and the exact bytes.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    status: StatusCode,
    content_type: Option<String>,
    cache_control: Option<String>,
    body: Vec<u8>,
}

/// The answer to a request with `token` (none when empty); `body` is sent as it is.
async fn show(router: &Router, method: &str, path: &str, token: &str, body: &str) -> Shown {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if !token.is_empty() {
        request = request.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    let (status, content_type, cache_control) = (
        response.status(),
        header("content-type"),
        header("cache-control"),
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Shown {
        status,
        content_type,
        cache_control,
        body: bytes.to_vec(),
    }
}

/// The status and the exact bytes of an answer.
pub(super) async fn raw(
    router: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
) -> (StatusCode, Vec<u8>) {
    let shown = show(router, method, path, token, body).await;
    (shown.status, shown.body)
}

/// The admin routes, with made-up ids in the paths.
fn routes() -> [(&'static str, String); 9] {
    let made_up = |template: &str| {
        template
            .replace("{invitation_id}", &Uuid::now_v7().to_string())
            .replace("{agent_id}", &Uuid::now_v7().to_string())
            .replace("{conversation_id}", &Uuid::now_v7().to_string())
            .replace("{message_id}", &Uuid::now_v7().to_string())
            .replace("{attachment_id}", &Uuid::now_v7().to_string())
    };
    [
        ("POST", INVITATIONS.to_owned()),
        ("GET", INVITATIONS.to_owned()),
        ("POST", made_up(REVOKE)),
        ("GET", AGENTS.to_owned()),
        ("DELETE", made_up(AGENT)),
        ("GET", made_up(CONVERSATIONS)),
        ("GET", made_up(MESSAGES)),
        ("GET", made_up(ATTACHMENT)),
        ("GET", made_up(CALLS)),
    ]
}

const ALL_PATHS: [&str; 8] = [
    INVITATIONS,
    REVOKE,
    AGENTS,
    AGENT,
    CONVERSATIONS,
    MESSAGES,
    ATTACHMENT,
    CALLS,
];

#[test]
fn the_routes_cover_exactly_the_public_admin_paths() {
    let mut served: Vec<&str> = ALL_PATHS.to_vec();
    served.sort_unstable();
    let mut listed = PUBLIC_ADMIN_PATHS.to_vec();
    listed.sort_unstable();
    assert_eq!(served, listed);
}

#[tokio::test]
async fn a_non_admin_gets_404_on_every_admin_route() {
    capture_logs();
    let (_world, auth, router, owner) = setup().await;
    let agent = agent_token(&auth, &owner).await;
    let former_admin = admin(&auth).await;
    auth.disable_person(former_admin.user_id).await.unwrap();
    // Paths no route matches: the answer a non-admin must not be able to tell apart.
    let mut missing = Vec::new();
    for path in ["/v1/nothing", "/v1/admin/agents/x/nothing"] {
        let shown = show(&router, "GET", path, &owner.access_token, "").await;
        assert_eq!(shown.status, StatusCode::NOT_FOUND, "{path}");
        assert!(!shown.body.is_empty(), "{path}");
        missing.push(shown);
    }
    assert_eq!(missing[0], missing[1]);
    let missing = &missing[0];

    for (method, path) in routes() {
        for caller in [&owner, &agent] {
            let shown = show(&router, method, &path, &caller.access_token, "{}").await;
            assert_eq!(&shown, missing, "{method} {path}");
        }
        let (status, _) = raw(&router, method, &path, &former_admin.access_token, "{}").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }

    let refused: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["event"] == "admin.refused")
        .collect();
    for caller in [&owner, &agent] {
        let own: Vec<&Value> = refused
            .iter()
            .filter(|event| event["user_id"] == caller.user_id.to_string())
            .collect();
        let mut seen: Vec<&str> = own
            .iter()
            .map(|event| event["route"].as_str().unwrap())
            .collect();
        seen.sort_unstable();
        seen.dedup();
        let mut expected = ALL_PATHS.to_vec();
        expected.sort_unstable();
        assert_eq!(seen, expected, "{own:?}");
        assert!(own.iter().all(|event| event["status"] == 404));
    }
}

/// A router and its `Api`, for calling `admin_of` itself.
fn api_of(auth: &Auth) -> Api {
    Api {
        auth: auth.clone(),
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: None,
        directory: Arc::new(crate::NoDirectory),
        templates: Arc::new(crate::templates::NoTemplates),
        call_history: Arc::new(crate::calls::NoCalls),
        agent_owners: Arc::new(crate::owners::NoAgentOwners),
        push_subscriptions: Arc::new(crate::NoPushSubscriptions),
        turn: Arc::new(crate::turn::Turn::disabled()),
    }
}

fn bearer(tokens: &Tokens) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let value = format!("Bearer {}", tokens.access_token);
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&value).unwrap());
    headers
}

async fn gate(api: &Api, tokens: &Tokens) -> Result<Uuid, AuthError> {
    admin_of(
        api,
        &bearer(tokens),
        None,
        Action::AGENT_MANAGEMENT,
        &mut OwnerAudit::default(),
    )
    .await
}

#[tokio::test]
async fn admin_of_refuses_an_unverified_or_disabled_account_in_the_query_too() {
    let (world, auth, _, _) = setup().await;
    let api = api_of(&auth);
    let person = password_admin(&auth, &world.pool).await;
    assert_eq!(gate(&api, &person).await, Ok(person.user_id));

    world.disable_by_sql(person.user_id).await;
    let refused = gate(&api, &person).await;
    assert!(
        matches!(refused, Err(AuthError::NotFound | AuthError::Unauthorized)),
        "{refused:?}"
    );
    sqlx::query("UPDATE auth.user_account SET disabled_at = NULL WHERE user_id = $1")
        .bind(person.user_id)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(gate(&api, &person).await, Ok(person.user_id));

    sqlx::query("UPDATE auth.user_account SET email_verified_at = NULL WHERE user_id = $1")
        .bind(person.user_id)
        .execute(&world.pool)
        .await
        .unwrap();
    let refused = gate(&api, &person).await;
    assert!(
        matches!(refused, Err(AuthError::NotFound | AuthError::Unauthorized)),
        "{refused:?}"
    );
}

/// Each clause of the admin test, one account at a time, set by SQL.
#[tokio::test]
async fn is_active_admin_is_false_for_a_disabled_or_unverified_admin() {
    let (world, auth, _, owner) = setup().await;
    let set = |column: &'static str, value: &'static str, user: Uuid| {
        let pool = world.pool.clone();
        async move {
            sqlx::query(&format!(
                "UPDATE auth.user_account SET {column} = {value} WHERE user_id = $1"
            ))
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let person = password_admin(&auth, &world.pool).await.user_id;
    assert!(auth.is_active_admin(person).await.unwrap());

    set("disabled_at", "now()", person).await;
    assert!(!auth.is_active_admin(person).await.unwrap(), "disabled");
    set("disabled_at", "NULL", person).await;
    set("email_verified_at", "NULL", person).await;
    assert!(!auth.is_active_admin(person).await.unwrap(), "unverified");
    set("email_verified_at", "now()", person).await;
    set("is_admin", "false", person).await;
    assert!(!auth.is_active_admin(person).await.unwrap(), "no flag");
    assert!(!auth.is_active_admin(owner.user_id).await.unwrap());
    assert!(!auth.is_active_admin(Uuid::now_v7()).await.unwrap());

    // An old app account says `user` too, and is no person.
    let app = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, handle, display_name, email_verified_at) \
         VALUES ($1, 'legacy_app', 'Legacy app', now())",
    )
    .bind(app)
    .execute(&world.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auth.external_identity (identity_id, provider, issuer, subject, user_id) \
         VALUES ($1, 'entra-app', 'issuer', 'subject', $2)",
    )
    .bind(Uuid::now_v7())
    .bind(app)
    .execute(&world.pool)
    .await
    .unwrap();
    set("is_admin", "true", app).await;
    assert!(!auth.is_active_admin(app).await.unwrap(), "app account");
}

#[tokio::test]
async fn an_admin_creates_lists_and_revokes() {
    capture_logs();
    let (_world, auth, router, _) = setup().await;
    let person = admin(&auth).await;
    let token = person.access_token.as_str();

    let (status, created) = call(&router, "POST", INVITATIONS, token, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let code = created["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 43);
    assert_eq!(created.as_object().unwrap().len(), 3);
    let invitation_id = created["invitation_id"].as_str().unwrap().to_owned();
    let (status, _) = raw(&router, "POST", INVITATIONS, token, "").await;
    assert_eq!(status, StatusCode::CREATED, "an empty body is no note");
    let body = json!({"note": "for Ann", "lifetime_hours": 24});
    let (status, noted) = call(&router, "POST", INVITATIONS, token, body).await;
    assert_eq!(status, StatusCode::CREATED, "{noted}");
    for bad in [json!({"lifetime_hours": 0}), json!({"colour": "red"})] {
        let (status, error) = call(&router, "POST", INVITATIONS, token, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], "invalid");
    }

    let (status, listed) = call(&router, "GET", INVITATIONS, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let invitations = listed["invitations"].as_array().unwrap();
    assert_eq!(invitations.len(), 3);
    assert_eq!(invitations[0]["note"], "for Ann");
    let mine = invitations
        .iter()
        .find(|invitation| invitation["invitation_id"] == invitation_id.as_str())
        .unwrap();
    assert_eq!(mine["state"], "waiting");
    assert_eq!(mine["created_by"]["user_id"], person.user_id.to_string());
    assert!(!listed.to_string().contains("\"code\""));
    assert!(!listed.to_string().contains(&code));

    let revoke = format!("{INVITATIONS}/{invitation_id}/revoke");
    let (status, first) = call(&router, "POST", &revoke, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["state"], "revoked");
    let (status, second) = call(&router, "POST", &revoke, token, json!({})).await;
    assert_eq!((status, &second), (StatusCode::OK, &first));
    for unknown in [Uuid::now_v7().to_string(), "not-a-uuid".to_owned()] {
        let path = format!("{INVITATIONS}/{unknown}/revoke");
        let (status, error) = call(&router, "POST", &path, token, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    }

    let ours: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["user_id"] == person.user_id.to_string())
        .collect();
    let named = |name: &str| ours.iter().filter(|event| event["event"] == name).count();
    assert_eq!(
        named("admin.refused"),
        0,
        "an admin's mistake is no refusal"
    );
    assert_eq!(named("admin.invitation.created"), 3);
    assert_eq!(named("admin.invitation.listed"), 1);
    assert_eq!(named("admin.invitation.revoked"), 2);
    let created_event = ours
        .iter()
        .find(|event| event["event"] == "admin.invitation.created")
        .unwrap();
    assert!(created_event["invitation_id"].is_string());
    let listed_event = ours
        .iter()
        .find(|event| event["event"] == "admin.invitation.listed")
        .unwrap();
    assert_eq!(listed_event["count"], 3);
    assert!(!captured_logs().contains(&code), "a code is never logged");
}

/// Revoking a used invitation changes nothing, so the line says how the invitation stands.
#[tokio::test]
async fn the_revoke_line_says_the_state_the_invitation_ended_in() {
    capture_logs();
    let (world, auth, router, guest) = setup().await;
    let person = admin(&auth).await;
    let waiting = world.invitation_by(Some(person.user_id)).await;
    let used = world.invitation_by(Some(person.user_id)).await;
    world.claim(&used.code, guest.user_id).await.unwrap();
    for (invitation, state) in [(waiting, "revoked"), (used, "used")] {
        let id = invitation.invitation_id.to_string();
        let path = format!("{INVITATIONS}/{id}/revoke");
        let (status, answer) = call(&router, "POST", &path, &person.access_token, json!({})).await;
        assert_eq!((status, &answer["state"]), (StatusCode::OK, &json!(state)));
        let event = security_events()
            .into_iter()
            .find(|event| {
                event["event"] == "admin.invitation.revoked" && event["invitation_id"] == id
            })
            .expect("the call is audited");
        assert_eq!(event["invitation_state"], state);
    }
}

#[tokio::test]
async fn clearing_the_flag_takes_effect_on_the_next_call() {
    let (_world, auth, router, _) = setup().await;
    let person = admin(&auth).await;
    let (status, _) = call(&router, "GET", INVITATIONS, &person.access_token, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    auth.set_admin_flag(person.user_id, false).await.unwrap();
    let (status, error) = call(&router, "GET", INVITATIONS, &person.access_token, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
}

#[tokio::test]
async fn the_agent_list_pages_by_id() {
    capture_logs();
    let (world, auth, router, owner) = setup().await;
    let person = admin(&auth).await;
    let token = person.access_token.as_str();
    let gone_owner = entra_user(&auth, Uuid::now_v7()).await.user_id;
    let first = insert_agent(&world.pool, owner.user_id, "agent_one", true, false).await;
    let second = insert_agent(&world.pool, owner.user_id, "agent_two", true, false).await;
    insert_agent(&world.pool, owner.user_id, "agent_pending", false, false).await;
    insert_agent(&world.pool, owner.user_id, "agent_deleted", true, true).await;
    let third = insert_agent(&world.pool, gone_owner, "agent_three", true, false).await;
    world.disable_by_sql(gone_owner).await;

    let (status, page) = call(
        &router,
        "GET",
        &format!("{AGENTS}?limit=2"),
        token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let ids = |page: &Value| -> Vec<String> {
        page["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|agent| agent["user_id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&page), [first.to_string(), second.to_string()]);
    assert_eq!(page["next"], second.to_string());
    let listed = &page["agents"][0];
    assert_eq!(listed["handle"], "agent_one");
    assert_eq!(listed["display_name"], "Name of agent_one");
    assert_eq!(listed["owner"]["user_id"], owner.user_id.to_string());
    assert_eq!(listed["owner"]["disabled"], false);
    assert_eq!(listed.as_object().unwrap().len(), 4);

    let path = format!("{AGENTS}?limit=2&after={second}");
    let (status, rest) = call(&router, "GET", &path, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert_eq!(ids(&rest), [third.to_string()]);
    assert!(rest.get("next").is_none());
    assert_eq!(rest["agents"][0]["owner"]["disabled"], true);
    assert_eq!(
        rest["agents"][0]["owner"]["user_id"],
        gone_owner.to_string()
    );

    let (_, all) = call(&router, "GET", AGENTS, token, json!({})).await;
    assert_eq!(ids(&all).len(), 3, "the default page holds all three");
    assert!(all.get("next").is_none());
    let counts: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["event"] == "admin.view.agents")
        .filter(|event| event["user_id"] == person.user_id.to_string())
        .map(|event| event["count"].clone())
        .collect();
    assert_eq!(counts, [json!(2), json!(1), json!(3)]);
}

#[tokio::test]
async fn bad_agent_list_queries_are_invalid() {
    capture_logs();
    let (_world, auth, router, _) = setup().await;
    let person = admin(&auth).await;
    for query in [
        "limit=0",
        "limit=101",
        "limit=x",
        "after=x",
        "limit=1&limit=2",
    ] {
        let path = format!("{AGENTS}?{query}");
        let (status, error) = call(&router, "GET", &path, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["code"], "invalid", "{query}");
    }
    let logged = security_events()
        .into_iter()
        .filter(|event| event["event"] == "admin.view.agents" && event["status"] == 400)
        .filter(|event| event["user_id"] == person.user_id.to_string())
        .count();
    assert_eq!(logged, 5, "a failed list of an admin is logged as the list");
}

#[tokio::test]
async fn invitation_routes_use_the_agent_management_limit() {
    let (_world, auth, router, _) = setup().await;
    let person = admin(&auth).await;
    for _ in 0..120 {
        let (status, _) = call(&router, "GET", INVITATIONS, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, error) = call(&router, "GET", INVITATIONS, &person.access_token, json!({})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn an_undecodable_invitation_id_is_gated_like_any_other() {
    capture_logs();
    let (_world, auth, router, owner) = setup().await;
    let person = admin(&auth).await;
    let path = format!("{INVITATIONS}/%FF/revoke");
    let (status, _) = raw(&router, "POST", &path, "", "{}").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let ordinary = show(&router, "POST", &path, &owner.access_token, "{}").await;
    let missing = show(&router, "GET", "/v1/nothing", &owner.access_token, "").await;
    assert_eq!(ordinary, missing);
    let (status, _) = raw(&router, "POST", &path, &person.access_token, "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let refused = security_events()
        .into_iter()
        .filter(|event| event["event"] == "admin.refused")
        .filter(|event| event["user_id"] == owner.user_id.to_string())
        .count();
    assert_eq!(refused, 1, "the ordinary token is logged");
}

#[tokio::test]
async fn head_is_audited_like_get_and_a_wrong_method_stays_405() {
    capture_logs();
    let (_world, auth, router, owner) = setup().await;
    let person = admin(&auth).await;
    let (status, _) = raw(&router, "HEAD", AGENTS, &person.access_token, "").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = raw(&router, "HEAD", AGENTS, &owner.access_token, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = raw(&router, "DELETE", AGENTS, &person.access_token, "").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let events = security_events();
    let seen = |name: &str, user: Uuid| {
        events
            .iter()
            .filter(|event| event["event"] == name && event["user_id"] == user.to_string())
            .count()
    };
    assert_eq!(seen("admin.view.agents", person.user_id), 1);
    assert_eq!(seen("admin.refused", owner.user_id), 1);
}

#[tokio::test]
async fn an_undecodable_agent_id_is_gated_like_any_other() {
    capture_logs();
    let (_world, auth, router, owner) = setup().await;
    let person = admin(&auth).await;
    let path = "/v1/admin/agents/%FF/conversations";
    let (status, _) = raw(&router, "GET", path, "", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let ordinary = show(&router, "GET", path, &owner.access_token, "").await;
    let missing = show(&router, "GET", "/v1/nothing", &owner.access_token, "").await;
    assert_eq!(ordinary, missing);
    let (status, _) = raw(&router, "GET", path, &person.access_token, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let refused: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["event"] == "admin.refused")
        .filter(|event| event["user_id"] == owner.user_id.to_string())
        .collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["route"], CONVERSATIONS);
}

#[tokio::test]
async fn an_undecodable_id_in_a_delete_is_gated_like_any_other() {
    capture_logs();
    let (world, auth, router, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "kept", true, false).await;
    let path = "/v1/admin/agents/%FF";
    let (status, _) = raw(&router, "DELETE", path, "", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let ordinary = show(&router, "DELETE", path, &owner.access_token, "").await;
    let missing = show(&router, "DELETE", "/v1/nothing", &owner.access_token, "").await;
    assert_eq!(ordinary, missing);
    let (status, _) = raw(&router, "DELETE", path, &person.access_token, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let kept: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NULL FROM auth.user_account WHERE user_id = $1")
            .bind(agent)
            .fetch_optional(&world.pool)
            .await
            .unwrap();
    assert_eq!(kept, Some(true));
}
