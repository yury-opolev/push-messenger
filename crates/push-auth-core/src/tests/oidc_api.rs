//! Sign-in through the configured OpenID providers: their setting, their routes, the
//! accounts, the security log and the whole service on sockets (Docker must be running).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

use super::entra_server::ready;
use super::{
    FakeIdentity, Offer, RequireGroup, World, capture_logs, captured_logs, security_events,
    world_with,
};
use crate::entra::testing::{KEY_A, KEY_B, TENANT, sign, sign_as, unix_now};
use crate::identity::Authenticator;
use crate::invitations::InvitationRequest;
use crate::oidc::testing::{CLIENT_ID, StubProvider};
use crate::oidc::{OidcSettings, OidcSignIn};
use crate::{Config, ConfigError, JoinPolicy, Overrides, serve_with};

const SUBJECT: &str = "subject-0001";

/// The variables every service needs, with `extra`.
fn variables(database: &str, redis: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let required = [
        ("PUSH_DATABASE_URL", database),
        ("PUSH_REDIS_URL", redis),
        ("PUSH_AUTH_PUBLIC_URL", "http://push.local"),
        ("PUSH_AUTH_TOKEN_AUDIENCE", "ws://push.local/v1/socket"),
        // base64 of 32 bytes of 0x07 and of 0x09.
        (
            "PUSH_AUTH_SIGNING_KEY",
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=",
        ),
        (
            "PUSH_AUTH_LINK_KEY",
            "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk=",
        ),
    ];
    required
        .iter()
        .chain(extra)
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn read(variables: &[(String, String)]) -> Result<Config, ConfigError> {
    Config::from_lookup(|name| {
        variables
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
}

/// A configuration whose datastores nothing listens for.
fn unreachable(extra: &[(&str, &str)]) -> Result<Config, ConfigError> {
    read(&variables(
        "postgres://postgres:postgres@127.0.0.1:1/postgres",
        "redis://127.0.0.1:1",
        extra,
    ))
}

/// A list of providers as written in `PUSH_OIDC_PROVIDERS`; their keys cannot be fetched.
fn list(ids: &[&str]) -> String {
    let providers: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "issuer": format!("https://{id}.example.com"),
                "jwks_url": "https://127.0.0.1:1/keys",
                "client_ids": [CLIENT_ID],
                "max_session_hours": 720,
            })
        })
        .collect();
    Value::from(providers).to_string()
}

#[test]
fn without_the_variable_there_is_no_provider() {
    assert!(unreachable(&[]).unwrap().oidc.is_empty());
    for empty in ["", "[]"] {
        let config = unreachable(&[("PUSH_OIDC_PROVIDERS", empty)]).unwrap();
        assert!(config.oidc.is_empty(), "{empty:?}");
    }
}

#[test]
fn a_bad_list_stops_the_start_up_and_names_the_variable() {
    for (bad, expected) in [
        ("{}".to_owned(), "must be a JSON list"),
        (list(&["entra"]), "provider 1: id is taken"),
        (list(&["google", "google"]), "provider 2: id is used twice"),
        (
            list(&["google"]).replace("https://google", "http://google"),
            "issuer",
        ),
    ] {
        let message = unreachable(&[("PUSH_OIDC_PROVIDERS", &bad)])
            .unwrap_err()
            .to_string();
        assert!(message.starts_with("PUSH_OIDC_PROVIDERS"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("example.com"), "{message}");
    }
}

#[test]
fn debug_output_of_the_configuration_shows_the_provider_ids_only() {
    let config = unreachable(&[("PUSH_OIDC_PROVIDERS", &list(&["google"]))]).unwrap();
    let shown = format!("{config:?}");
    assert!(shown.contains(r#"id: "google""#), "{shown}");
    for hidden in [CLIENT_ID, "google.example.com", "127.0.0.1:1/keys"] {
        assert!(!shown.contains(hidden), "{hidden}: {shown}");
    }
}

struct Answer {
    status: StatusCode,
    json: Value,
}

async fn call(
    world: &World,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-real-ip", "198.51.100.7")
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
    let response = world
        .router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Answer {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn post(world: &World, uri: &str, body: Value) -> Answer {
    call(world, Method::POST, uri, None, Some(body)).await
}

/// `world`, also offering the sign-in of `providers`.
fn offering(mut world: World, providers: Vec<OidcSignIn>) -> World {
    world.auth = world.auth.clone().with_oidc(providers);
    world.router = super::routes(&world.auth);
    world
}

/// A world with Entra ID and the provider `google` of a stub.
async fn google_world() -> (World, StubProvider) {
    let provider = StubProvider::start().await;
    let world = world_with(Offer::Entra, None, None).await;
    (offering(world, vec![provider.sign_in()]), provider)
}

/// Signs in with `token` and registers a device: the device's tokens.
async fn with_device(world: &World, uri: &str, token: &str) -> Value {
    let signed_in = post(world, uri, json!({"token": token})).await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.json);
    let device = call(
        world,
        Method::POST,
        "/v1/devices",
        signed_in.json["registration_token"].as_str(),
        Some(json!({"name": "Laptop", "platform": "web", "registration_id": Uuid::now_v7()})),
    )
    .await;
    assert_eq!(device.status, StatusCode::CREATED, "{}", device.json);
    device.json
}

async fn user_id(world: &World, tokens: &Value) -> Value {
    let me = call(
        world,
        Method::GET,
        "/v1/users/me",
        tokens["access_token"].as_str(),
        None,
    )
    .await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.json);
    me.json["user_id"].clone()
}

/// The code of a new invitation of the operator.
async fn invitation_code(world: &World) -> String {
    world
        .auth
        .create_invitation(None, InvitationRequest::default())
        .await
        .unwrap()
        .code
}

async fn refresh(world: &World, tokens: &Value) -> Answer {
    let body = json!({"refresh_token": tokens["refresh_token"]});
    post(world, "/v1/auth/refresh", body).await
}

#[tokio::test]
async fn an_unknown_provider_has_no_route() {
    let world = world_with(Offer::Entra, None, None).await;
    let body = json!({"token": "any"});
    let without = post(&world, "/v1/auth/google", body.clone()).await;
    assert_eq!(without.status, StatusCode::NOT_FOUND);
    let (world, _provider) = google_world().await;
    let other = post(&world, "/v1/auth/apple", body).await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_person_signs_in_registers_a_device_and_keeps_the_account() {
    let (world, provider) = google_world().await;
    let token = provider.token(SUBJECT);
    let tokens = with_device(&world, "/v1/auth/google", &token).await;
    let first = user_id(&world, &tokens).await;
    let again = post(
        &world,
        "/v1/auth/google",
        json!({"token": provider.token(SUBJECT), "device_id": tokens["device_id"]}),
    )
    .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.json);
    assert_eq!(user_id(&world, &again.json).await, first);
    let other_device = with_device(&world, "/v1/auth/google", &token).await;
    assert_eq!(user_id(&world, &other_device).await, first);
    assert_eq!(world.accounts().await, 1);
}

#[tokio::test]
async fn the_same_address_through_entra_is_another_account() {
    let (world, provider) = google_world().await;
    let google = with_device(&world, "/v1/auth/google", &provider.token(SUBJECT)).await;
    let person = "55555555-0000-4000-8000-000000000005";
    let mut claims = world.stub.user_claims(TENANT, person);
    claims["email"] = provider.claims(SUBJECT)["email"].clone();
    let entra = with_device(&world, "/v1/auth/entra", &sign(KEY_A, &claims)).await;
    assert_ne!(
        user_id(&world, &google).await,
        user_id(&world, &entra).await
    );
    assert_eq!(world.accounts().await, 2);
    let addresses: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT email FROM auth.external_identity")
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(addresses, ["test.person@example.com"]);
}

#[tokio::test]
async fn under_the_invite_policy_only_a_new_person_needs_a_code() {
    let (world, provider) = google_world().await;
    let world = world.under(JoinPolicy::Invite);
    let token = provider.token(SUBJECT);
    let refused = post(&world, "/v1/auth/google", json!({"token": token})).await;
    assert_eq!(refused.json["error"]["code"], "invitation_required");
    assert_eq!(world.accounts().await, 0);
    let code = invitation_code(&world).await;
    let body = json!({"token": token, "invitation_code": code});
    let joined = post(&world, "/v1/auth/google", body).await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.json);
    let known = post(&world, "/v1/auth/google", json!({"token": token})).await;
    assert_eq!(known.status, StatusCode::OK, "{}", known.json);
    assert_eq!(world.accounts().await, 1);
}

#[tokio::test]
async fn a_refused_token_is_token_invalid_and_the_log_says_why() {
    capture_logs();
    let provider = StubProvider::start().await;
    let settings = OidcSettings {
        id: "refusing".to_owned(),
        ..provider.settings()
    };
    let sign_in = OidcSignIn::with_timing(settings, super::quick()).unwrap();
    let world = offering(world_with(Offer::Entra, None, None).await, vec![sign_in]);
    let forged = sign_as(KEY_B, KEY_A.kid, &provider.claims("never-logged-subject"));
    let answer = post(&world, "/v1/auth/refusing", json!({"token": forged})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.json["error"]["code"], "token_invalid");
    assert!(security_events().iter().any(|event| {
        event["event"] == "auth.external.rejected"
            && event["provider"] == "refusing"
            && event["reason"] == "signature"
    }));
    for hidden in [forged.as_str(), "never-logged-subject"] {
        assert!(!captured_logs().contains(hidden));
    }
}

#[tokio::test]
async fn each_answer_of_a_configured_route_is_an_external_sign_in_event() {
    capture_logs();
    let provider = StubProvider::start().await;
    let settings = OidcSettings {
        id: "audited".to_owned(),
        ..provider.settings()
    };
    let sign_in = OidcSignIn::with_timing(settings, super::quick()).unwrap();
    let world = offering(world_with(Offer::Entra, None, None).await, vec![sign_in]);
    let good = json!({"token": provider.token(SUBJECT)});
    assert_eq!(
        post(&world, "/v1/auth/audited", good).await.status,
        StatusCode::OK
    );
    let bad = json!({"token": "not.a.token"});
    assert_eq!(
        post(&world, "/v1/auth/audited", bad).await.status,
        StatusCode::UNAUTHORIZED
    );
    let events: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["route"] == "/v1/auth/audited")
        .map(|event| event["event"].clone())
        .collect();
    assert_eq!(events, ["auth.external.success", "auth.external.failure"]);
}

#[tokio::test]
async fn the_admission_is_asked_for_a_configured_provider() {
    let provider = StubProvider::start().await;
    let admission = RequireGroup::new("staff");
    let world = world_with(Offer::Entra, None, Some(admission.clone())).await;
    let world = offering(world, vec![provider.sign_in()]);
    let mut claims = provider.claims(SUBJECT);
    let outsider = json!({"token": sign(KEY_A, &claims)});
    let refused = post(&world, "/v1/auth/google", outsider).await;
    assert_eq!(refused.json["error"]["code"], "sign_in_not_permitted");
    assert_eq!(world.accounts().await, 0);
    claims["groups"] = json!(["staff"]);
    let member = json!({"token": sign(KEY_A, &claims)});
    let admitted = post(&world, "/v1/auth/google", member).await;
    assert_eq!(admitted.status, StatusCode::OK, "{}", admitted.json);
    assert_eq!(admission.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_disabled_person_is_refused_with_or_without_a_device_and_a_code() {
    let (world, provider) = google_world().await;
    let token = provider.token(SUBJECT);
    let tokens = with_device(&world, "/v1/auth/google", &token).await;
    let person = user_id(&world, &tokens).await;
    let person = Uuid::parse_str(person.as_str().unwrap()).unwrap();
    world.disable_by_sql(person).await;
    let world = world.under(JoinPolicy::Invite);
    let code = invitation_code(&world).await;
    for body in [
        json!({"token": token}),
        json!({"token": token, "device_id": tokens["device_id"]}),
        json!({"token": token, "invitation_code": code}),
    ] {
        let refused = post(&world, "/v1/auth/google", body).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.json);
        assert_eq!(refused.json["error"]["code"], "sign_in_not_permitted");
    }
    assert_eq!(world.accounts().await, 1);
    // The code was not used up.
    let newcomer = json!({"token": provider.token("subject-0002"), "invitation_code": code});
    let joined = post(&world, "/v1/auth/google", newcomer).await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.json);
}

#[tokio::test]
async fn a_wrong_or_used_invitation_code_is_refused() {
    let (world, provider) = google_world().await;
    let world = world.under(JoinPolicy::Invite);
    let code = invitation_code(&world).await;
    let join = async |subject: &str, code: &str| {
        let body = json!({"token": provider.token(subject), "invitation_code": code});
        post(&world, "/v1/auth/google", body).await
    };
    let wrong = join(SUBJECT, "not-a-code-of-anybody").await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{}", wrong.json);
    assert_eq!(wrong.json["error"]["code"], "invitation_invalid");
    assert_eq!(world.accounts().await, 0);
    let first = join(SUBJECT, &code).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.json);
    let used = join("subject-0002", &code).await;
    assert_eq!(used.status, StatusCode::FORBIDDEN, "{}", used.json);
    assert_eq!(used.json["error"]["code"], "invitation_invalid");
    assert_eq!(world.accounts().await, 1);
}

#[tokio::test]
async fn the_limit_for_each_address_is_one_count_with_entra() {
    let (world, provider) = google_world().await;
    let bad = json!({"token": "not.a.token"});
    for route in ["/v1/auth/entra", "/v1/auth/google"] {
        for _ in 0..30 {
            let refused = post(&world, route, bad.clone()).await;
            assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{route}");
        }
    }
    let good = json!({"token": provider.token(SUBJECT)});
    for (route, body) in [("/v1/auth/google", good), ("/v1/auth/entra", bad)] {
        let limited = post(&world, route, body).await;
        assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS, "{route}");
    }
}

#[tokio::test]
async fn a_renewal_takes_a_uuid_as_its_request_id() {
    let (world, provider) = google_world().await;
    let tokens = with_device(&world, "/v1/auth/google", &provider.token(SUBJECT)).await;
    let renew = |id: Value| {
        let body = json!({"refresh_token": tokens["refresh_token"], "request_id": id});
        post(&world, "/v1/auth/refresh", body)
    };
    for wrong in [json!("not a uuid"), json!(""), json!(7)] {
        let refused = renew(wrong).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert!(
            refused.json["error"]["code"].is_string(),
            "{}",
            refused.json
        );
    }
    // Nothing was rotated, so the token still works; and a repeat gets the same answer.
    let id = json!(Uuid::new_v4());
    let renewed = renew(id.clone()).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.json);
    let again = renew(id).await;
    assert_eq!(again.json["refresh_token"], renewed.json["refresh_token"]);
}

#[tokio::test]
async fn refresh_works_until_the_longest_session_of_the_provider_ends() {
    let (world, provider) = google_world().await;
    let before = unix_now();
    let tokens = with_device(&world, "/v1/auth/google", &provider.token(SUBJECT)).await;
    let ends: i64 = sqlx::query_scalar("SELECT session_expires_at FROM auth.device")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    let session = i64::try_from(provider.settings().max_session.as_secs()).unwrap();
    assert!((before + session..=unix_now() + session).contains(&ends));
    let renewed = refresh(&world, &tokens).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.json);
    sqlx::query("UPDATE auth.device SET session_expires_at = $1")
        .bind(unix_now() - 1)
        .execute(&world.pool)
        .await
        .unwrap();
    let ended = refresh(&world, &renewed.json).await;
    assert_eq!(ended.json["error"]["code"], "session_expired");
}

#[tokio::test]
async fn the_providers_are_offered_after_the_others_and_share_their_keys_with_warm() {
    let (google, apple) = (StubProvider::start().await, StubProvider::start().await);
    let second = OidcSettings {
        id: "apple".to_owned(),
        ..apple.settings()
    };
    let second = OidcSignIn::with_timing(second, super::quick()).unwrap();
    let external: Arc<dyn Authenticator> = FakeIdentity::new("acme");
    let world = world_with(Offer::Entra, Some(external), None).await;
    let world = offering(world, vec![google.sign_in(), second]);
    let offered = world.auth.authenticators();
    let ids: Vec<&str> = offered.iter().map(|one| one.provider()).collect();
    assert_eq!(ids, ["entra", "acme", "google", "apple"]);
    for authenticator in offered {
        authenticator.warm().await;
    }
    assert_eq!(google.openid.jwks_fetches(), 1);
    assert_eq!(apple.openid.jwks_fetches(), 1);
    let signed_in = post(
        &world,
        "/v1/auth/google",
        json!({"token": google.token(SUBJECT)}),
    )
    .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.json);
    assert_eq!(google.openid.jwks_fetches(), 1, "the warmed keys are used");
}

#[tokio::test]
async fn an_id_of_an_authenticator_of_ones_own_stops_the_start_up() {
    let config = unreachable(&[
        ("PUSH_AUTH_PROVIDERS", "external"),
        ("PUSH_OIDC_PROVIDERS", &list(&["google", "acme"])),
    ])
    .unwrap();
    let authenticator: Arc<dyn Authenticator> = FakeIdentity::new("acme");
    let overrides = Overrides {
        authenticator: Some(authenticator),
        admission: None,
    };
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let health = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let serving = serve_with(config, http, health, CancellationToken::new(), overrides);
    let started = tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("start-up stops at once");
    let message = started.unwrap_err().to_string();
    assert!(message.contains("PUSH_OIDC_PROVIDERS"), "{message}");
    assert!(message.contains(r#""acme""#), "{message}");
}

/// The whole service from its variables: password sign-in, two providers and an admission.
#[tokio::test]
async fn the_service_serves_and_warms_each_configured_provider() {
    capture_logs();
    let postgres = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start Postgres (is Docker running?)");
    let redis = Redis::default()
        .with_tag("7-alpine")
        .start()
        .await
        .expect("start Redis");
    let database = format!(
        "postgres://postgres:postgres@127.0.0.1:{}/postgres",
        postgres.get_host_port_ipv4(5432).await.unwrap()
    );
    let redis_url = format!(
        "redis://127.0.0.1:{}",
        redis.get_host_port_ipv4(6379).await.unwrap()
    );
    let providers = list(&["served-first", "served-second"]);
    let config = read(&variables(
        &database,
        &redis_url,
        &[("PUSH_OIDC_PROVIDERS", &providers)],
    ))
    .unwrap();
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let health = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr, health_addr) = (http.local_addr().unwrap(), health.local_addr().unwrap());
    let shutdown = CancellationToken::new();
    let overrides = Overrides {
        authenticator: None,
        admission: Some(RequireGroup::new("staff")),
    };
    let server = tokio::spawn(serve_with(
        config,
        http,
        health,
        shutdown.clone(),
        overrides,
    ));

    let client = reqwest::Client::new();
    ready(&client, health_addr).await;
    for id in ["served-first", "served-second"] {
        let answer = client
            .post(format!("http://{addr}/v1/auth/{id}"))
            .json(&json!({"token": "not.a.token"}))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 401, "{id}");
        wait_for_warning(id).await;
    }

    shutdown.cancel();
    server.await.unwrap().unwrap();
}

/// Waits until the failed fetch of the keys of `provider` at start-up is in the log.
async fn wait_for_warning(provider: &str) {
    let warned = || {
        captured_logs().lines().any(|line| {
            line.contains("sign-ins try again")
                && line.contains(&format!(r#""provider":"{provider}""#))
        })
    };
    for _ in 0..240 {
        if warned() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the keys of {provider} were not fetched at start-up");
}
