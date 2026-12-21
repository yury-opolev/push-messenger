//! The admin API (spec AC10): each selector, refusals, the rate limit, the relay events
//! and the security log, through the admin router.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use super::{
    FakeIdentity, Offer, World, capture_logs, captured_logs, entra_user, password_user,
    security_events, world, world_with,
};
use crate::admin::{AdminApi, admin_router};
use crate::entra::testing::TENANT;
use crate::error::AuthError;
use crate::limits::{Limits, MemoryCounter};

const ADMIN_TOKEN: &str = "admin-token-of-the-auth-svc-tests-0123456789";

#[tokio::test]
async fn the_generic_external_selector_revokes_prelinked_entra_app_sessions() {
    let world = world(Offer::Entra).await;
    let object = Uuid::now_v7();
    let device = entra_user(&world.auth, object).await;
    // Fixture only: a pre-linked app account, not production enrollment.
    sqlx::query("UPDATE auth.external_identity SET provider = 'entra-app' WHERE user_id = $1")
        .bind(device.user_id)
        .execute(&world.pool)
        .await
        .unwrap();
    let (status, answer) = revoke(
        &admin(&world),
        Some(ADMIN_TOKEN),
        json!({
            "external": {"provider": "entra-app", "issuer": TENANT, "subject": object}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"user_id":device.user_id, "devices_revoked":1})
    );
    assert_eq!(
        world.auth.refresh(&device.refresh_token).await,
        Err(AuthError::Unauthorized)
    );
}

fn admin(world: &World) -> Router {
    admin_router(AdminApi::new(
        world.auth.clone(),
        Limits::new(Arc::new(MemoryCounter::default())),
        ADMIN_TOKEN,
    ))
}

async fn revoke(router: &Router, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
    admin_call(
        router,
        bearer,
        "POST",
        "/v1/admin/users/revoke-sessions",
        body,
    )
    .await
}

pub(super) async fn admin_call(
    router: &Router,
    bearer: Option<&str>,
    method: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let mut request = request.body(Body::from(body.to_string())).unwrap();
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

#[tokio::test]
async fn agent_limit_admin_selectors_validation_authorization_and_audit() {
    capture_logs();
    let (world, auth, _, owner) = super::agents::setup().await;
    let routes = admin_router(AdminApi::new(
        auth.clone(),
        Limits::new(Arc::new(MemoryCounter::default())),
        ADMIN_TOKEN,
    ));
    let object = Uuid::now_v7();
    let erin = entra_user(&auth, object).await;
    let uri = "/v1/admin/users/agent-limit";
    for selector in [
        json!({"user_id": owner.user_id}),
        json!({"handle": "@Owner"}),
        json!({"entra": {"tenant_id": TENANT, "object_id": object}}),
        json!({"external": {"provider": "entra", "issuer": TENANT, "subject": object}}),
    ] {
        let expected = if selector.get("entra").is_some() || selector.get("external").is_some() {
            erin.user_id
        } else {
            owner.user_id
        };
        let mut body = selector;
        body["agent_limit"] = json!(10);
        let (status, answer) = admin_call(&routes, Some(ADMIN_TOKEN), "POST", uri, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            answer,
            json!({"user_id": expected, "agent_limit": 10, "effective_limit":10, "agents":0})
        );
    }
    for value in [0, 100, 10] {
        let (status, answer) = admin_call(
            &routes,
            Some(ADMIN_TOKEN),
            "POST",
            uri,
            json!({"user_id":owner.user_id,"agent_limit":value}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["effective_limit"], value);
    }
    for query in [format!("user_id={}", owner.user_id), "handle=owner".into()] {
        let (status, answer) = admin_call(
            &routes,
            Some(ADMIN_TOKEN),
            "GET",
            &format!("{uri}?{query}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["effective_limit"], 10);
    }
    let pending = auth
        .reserve_agent(super::agents::caller(&owner), "admin_agent", "Agent")
        .await
        .unwrap();
    for body in [
        json!({"user_id": pending.user_id, "agent_limit": 3}),
        json!({"user_id": owner.user_id, "agent_limit": -1}),
        json!({"user_id": owner.user_id, "agent_limit": 101}),
        json!({"user_id": owner.user_id, "agent_limit": 1.5}),
        json!({"user_id": owner.user_id, "agent_limit": "3"}),
        json!({"user_id": owner.user_id}),
        json!({"user_id": owner.user_id, "handle":"owner", "agent_limit":3}),
    ] {
        assert_eq!(
            admin_call(&routes, Some(ADMIN_TOKEN), "POST", uri, body.clone())
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert_eq!(
        admin_call(
            &routes,
            Some(ADMIN_TOKEN),
            "GET",
            &format!("{uri}?user_id={}", pending.user_id),
            Value::Null
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    for method in ["POST", "GET"] {
        let path = if method == "GET" {
            format!("{uri}?handle=missing")
        } else {
            uri.into()
        };
        for token in [None, Some("wrong")] {
            assert_eq!(
                admin_call(
                    &routes,
                    token,
                    method,
                    &path,
                    json!({"handle":"missing", "agent_limit":3})
                )
                .await
                .0,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            admin_call(
                &routes,
                Some(ADMIN_TOKEN),
                method,
                &path,
                json!({"handle":"missing", "agent_limit":3})
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    let (status, answer) = admin_call(
        &routes,
        Some(ADMIN_TOKEN),
        "POST",
        uri,
        json!({"user_id":owner.user_id,"agent_limit":null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answer,
        json!({"user_id":owner.user_id,"agent_limit":null,"effective_limit":2,"agents":1})
    );
    let id = owner.user_id.to_string();
    let event = security_events()
        .into_iter()
        .find(|event| {
            event["event"] == "auth.admin.agent_limit_changed"
                && event["user_id"] == id
                && event["old_value"] == "10"
                && event["new_value"] == "null"
        })
        .expect("override clearing is audited explicitly");
    assert_eq!(event["actor"], "admin_token");
    assert!(!captured_logs().contains(ADMIN_TOKEN));

    // Both methods share the authenticated admin budget.
    let limited = admin(&world);
    for i in 0..60 {
        let (method, path, body) = if i % 2 == 0 {
            ("GET", format!("{uri}?handle=owner"), Value::Null)
        } else {
            (
                "POST",
                uri.into(),
                json!({"handle":"owner","agent_limit":null}),
            )
        };
        assert_eq!(
            admin_call(&limited, Some(ADMIN_TOKEN), method, &path, body)
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        admin_call(
            &limited,
            Some(ADMIN_TOKEN),
            "GET",
            &format!("{uri}?handle=owner"),
            Value::Null
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn an_operator_signs_a_user_out_of_every_device_by_handle_id_or_entra_identity() {
    capture_logs();

    let world = world(Offer::Both).await;
    let router = admin(&world);
    let alice = password_user(&world.auth, &world.pool, "alice", 2).await;
    let erin_oid = Uuid::now_v7();
    let erin = entra_user(&world.auth, erin_oid).await;

    let (status, answer) = revoke(&router, Some(ADMIN_TOKEN), json!({"handle": "@Alice"})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"user_id": alice[0].user_id, "devices_revoked": 2})
    );
    for tokens in &alice {
        assert_eq!(
            world.auth.refresh(&tokens.refresh_token).await,
            Err(AuthError::Unauthorized)
        );
        assert_eq!(
            world.auth.authenticate(&tokens.access_token).await,
            Err(AuthError::Unauthorized)
        );
    }
    let relayed: Vec<Value> = world
        .outbox()
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "device.revoked")
        .map(|(_, payload)| payload["device_id"].clone())
        .collect();
    assert_eq!(
        relayed,
        alice
            .iter()
            .map(|tokens| json!(tokens.device_id))
            .collect::<Vec<_>>()
    );
    // Nothing is left to revoke; the account stays and may sign in again.
    let (status, again) = revoke(
        &router,
        Some(ADMIN_TOKEN),
        json!({"user_id": alice[0].user_id}),
    )
    .await;
    assert_eq!(
        (status, again["devices_revoked"].clone()),
        (StatusCode::OK, json!(0))
    );
    assert!(
        world
            .auth
            .login("alice@example.com", "correct horse")
            .await
            .is_ok()
    );

    let (status, answer) = revoke(
        &router,
        Some(ADMIN_TOKEN),
        json!({"entra": {"tenant_id": TENANT, "object_id": erin_oid}}),
    )
    .await;
    assert_eq!(
        (status, answer["devices_revoked"].clone()),
        (StatusCode::OK, json!(1))
    );
    assert_eq!(
        world.auth.refresh(&erin.refresh_token).await,
        Err(AuthError::Unauthorized)
    );

    let alice_id = alice[0].user_id.to_string();
    let event = security_events()
        .into_iter()
        .find(|event| {
            event["event"] == "auth.admin.sessions_revoked" && event["user_id"] == alice_id.as_str()
        })
        .expect("the revocation is a security event");
    assert_eq!(event["selector"], "handle");
    assert_eq!(event["devices"], 2);
    assert!(!captured_logs().contains(ADMIN_TOKEN));
}

#[tokio::test]
async fn the_admin_api_refuses_wrong_tokens_and_bodies_and_is_rate_limited() {
    let world = world(Offer::Both).await;
    let router = admin(&world);
    password_user(&world.auth, &world.pool, "alice", 1).await;
    let short = &ADMIN_TOKEN[1..];
    for bearer in [
        None,
        Some("wrong-token-wrong-token-wrong-token-wrong"),
        Some(short),
    ] {
        let (status, answer) = revoke(&router, bearer, json!({"handle": "alice"})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bearer:?}");
        assert_eq!(answer["error"]["code"], "unauthorized");
    }
    for body in [
        json!({}),
        json!({"user_id": Uuid::now_v7(), "handle": "alice"}),
        json!({"handle": "x"}),
        json!({"user": "alice"}),
    ] {
        let (status, _) = revoke(&router, Some(ADMIN_TOKEN), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    for body in [
        json!({"user_id": Uuid::now_v7()}),
        json!({"handle": "nobody"}),
    ] {
        let (status, answer) = revoke(&router, Some(ADMIN_TOKEN), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer["error"]["code"], "user_not_found");
    }
    // Failed authentications lock the IP out of further guesses (20 per 15 minutes, 3 so
    // far), but never the holder of the token: they are counted on their own.
    for _ in 0..17 {
        let (status, _) = revoke(
            &router,
            Some("wrong-token-wrong-token-wrong-token-wrong"),
            json!({"handle": "nobody"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, answer) = revoke(&router, None, json!({"handle": "nobody"})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(answer["error"]["code"], "rate_limited");
    let (status, _) = revoke(&router, Some(ADMIN_TOKEN), json!({"handle": "nobody"})).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the token holder is not locked out"
    );
    // Authenticated calls: 60 per 15 minutes per IP, 7 so far.
    for _ in 0..53 {
        let (status, _) = revoke(&router, Some(ADMIN_TOKEN), json!({"handle": "nobody"})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = revoke(&router, Some(ADMIN_TOKEN), json!({"handle": "alice"})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn an_operator_signs_out_an_external_identity() {
    capture_logs();
    let world = world_with(Offer::Password, Some(FakeIdentity::new("acme")), None).await;
    let router = admin(&world);
    let issuer = "https://id.acme.test/";
    let subject = format!("s-{}", Uuid::now_v7());
    let principal = crate::identity::Principal {
        provider: "acme".to_owned(),
        issuer: issuer.to_owned(),
        subject: subject.clone(),
        name: None,
        email: None,
        claims: serde_json::Map::new(),
    };
    let signed_in = world.auth.sign_in_external(&principal, None).await.unwrap();
    let tokens = world
        .auth
        .register_device(
            &signed_in.registration.token,
            Uuid::now_v7(),
            "Laptop",
            "web",
        )
        .await
        .unwrap();

    let selector = json!({"external": {"provider": "acme", "issuer": issuer, "subject": subject}});
    let (status, answer) = revoke(&router, Some(ADMIN_TOKEN), selector).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"user_id": signed_in.user_id, "devices_revoked": 1})
    );
    assert_eq!(
        world.auth.refresh(&tokens.refresh_token).await,
        Err(AuthError::Unauthorized)
    );
    let user = signed_in.user_id.to_string();
    let event = security_events()
        .into_iter()
        .find(|event| {
            event["event"] == "auth.admin.sessions_revoked" && event["user_id"] == user.as_str()
        })
        .expect("the revocation is a security event");
    assert_eq!(event["selector"], "external");
    assert!(!captured_logs().contains(&subject));

    let long_subject = "s".repeat(129);
    let long_issuer = "i".repeat(257);
    for body in [
        json!({"external": {"provider": "Acme", "issuer": issuer, "subject": "s"}}),
        json!({"external": {"provider": "acme", "issuer": issuer, "subject": long_subject}}),
        json!({"external": {"provider": "acme", "issuer": long_issuer, "subject": "s"}}),
        json!({"external": {"provider": "acme", "issuer": "", "subject": "s"}}),
        json!({"external": {"provider": "acme", "issuer": issuer, "subject": ""}}),
        json!({"external": {"provider": "acme", "issuer": issuer}}),
        json!({"external": {"provider": "acme", "issuer": issuer, "subject": "s", "x": 1}}),
        json!({"external": {"provider": "acme", "issuer": issuer, "subject": "s"}, "handle": "x"}),
    ] {
        let (status, answer) = revoke(&router, Some(ADMIN_TOKEN), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer["error"]["code"], "invalid", "{body}");
    }
    let (status, answer) = revoke(
        &router,
        Some(ADMIN_TOKEN),
        json!({"external": {"provider": "acme", "issuer": issuer, "subject": "nobody"}}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"]["code"], "user_not_found");
}
