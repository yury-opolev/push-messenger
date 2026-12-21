//! The operator routes for people when no `tracing` subscriber is set. `tracing` then
//! hands each event to the `log` crate, and builds the fields of the event for that
//! logger. A service that sets no subscriber, or a test of another file that sets one,
//! never runs that second copy of the fields. This file runs it: it is a test binary of
//! its own, and it never sets a subscriber. A real PostgreSQL is needed (Docker must be
//! running).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use push_auth_core::limits::{Limits, MemoryCounter};
use push_auth_core::links::LinkSigner;
use push_auth_core::password::Passwords;
use push_auth_core::tokens::AccessTokens;
use push_auth_core::{AdminApi, Auth, JoinPolicy, Settings, admin_router, migrate_database};
use serde_json::{Value, json};
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tower::ServiceExt;
use tracing::log::{Level, LevelFilter, Log, Metadata, Record};
use uuid::Uuid;

const TOKEN: &str = "operator-token-of-the-log-fallback-test-0123456789";

/// Every record of target `security`, as `(level, text)`.
static RECORDS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

struct Recorder;

impl Log for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        if record.target() == "security" {
            let text = record.args().to_string();
            RECORDS.lock().unwrap().push((record.level(), text));
        }
    }

    fn flush(&self) {}
}

struct World {
    _container: ContainerAsync<Postgres>,
    pool: PgPool,
    router: Router,
}

async fn world() -> World {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.expect("migrate");
    let pool = PgPool::connect(&url).await.expect("connect");
    let settings = Settings {
        public_url: "https://api.example.com/".to_owned(),
        passwords: Passwords::new(64, 1, 1).unwrap(),
        links: LinkSigner::new(vec![3; 32]).unwrap(),
        tokens: AccessTokens::from_seed(&[5; 32], "wss://api.example.com/v1/socket").unwrap(),
        hash_concurrency: 4,
        hash_queue: 64,
        hash_wait: Duration::from_secs(5),
    };
    let auth = Auth::new(pool.clone(), settings).with_join_policy(JoinPolicy::Invite);
    let limits = Limits::new(Arc::new(MemoryCounter::default()));
    let router = admin_router(AdminApi::new(auth, limits, TOKEN));
    World {
        _container: container,
        pool,
        router,
    }
}

/// A person who may be an admin, found by `handle`.
async fn insert_person(pool: &PgPool, handle: &str) -> Uuid {
    let user_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, handle, display_name, kind, email_verified_at) \
         VALUES ($1, $2, 'Person', 'user', now())",
    )
    .bind(user_id)
    .bind(handle)
    .execute(pool)
    .await
    .unwrap();
    user_id
}

/// One call with the operator token; the body is sent as it is.
async fn send(router: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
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

/// The one record that names `event`.
fn only_record(event: &str) -> (Level, String) {
    let records = RECORDS.lock().unwrap();
    let found: Vec<&(Level, String)> = records
        .iter()
        .filter(|(_, text)| text.contains(event))
        .collect();
    assert_eq!(found.len(), 1, "{event} in {records:?}");
    found[0].clone()
}

fn assert_record(event: &str, level: Level, fields: &[&str]) {
    let (found, text) = only_record(event);
    assert_eq!(found, level, "{text}");
    for field in fields {
        assert!(text.contains(field), "{field} is not in {text}");
    }
    assert!(text.contains("actor=\"admin_token\""), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn every_operator_route_for_people_logs_to_the_log_crate_without_a_subscriber() {
    tracing::log::set_logger(&Recorder).expect("no other logger");
    tracing::log::set_max_level(LevelFilter::Info);
    let world = world().await;
    let id = insert_person(&world.pool, "log_person").await;
    let who = id.to_string();
    let by_handle = json!({"handle": "log_person"}).to_string();
    let router = &world.router;

    let flag = json!({"handle": "log_person", "is_admin": true}).to_string();
    send_ok(router, "POST", "/v1/admin/users/admin", &flag).await;
    let changed = [
        &who,
        "old_value=false",
        "new_value=true",
        "selector=\"handle\"",
        "10.0.0.9",
    ];
    assert_record("auth.admin.admin_flag_changed", Level::Warn, &changed);

    send_ok(router, "GET", "/v1/admin/users/admin?handle=log_person", "").await;
    let read = [&who, "selector=\"handle\"", "10.0.0.9"];
    assert_record("auth.admin.admin_flag_read", Level::Info, &read);

    send_ok(router, "POST", "/v1/admin/users/disable", &by_handle).await;
    let disabled = [
        &who,
        "devices_revoked=0",
        "selector=\"handle\"",
        "admin_flag_cleared=true",
        "invitations_revoked=0",
    ];
    assert_record("auth.admin.user_disabled", Level::Warn, &disabled);

    send_ok(router, "POST", "/v1/admin/users/enable", &by_handle).await;
    assert_record(
        "auth.admin.user_enabled",
        Level::Warn,
        &[&who, "selector=\"handle\"", "10.0.0.9"],
    );

    let (_, made) = send_ok(router, "POST", "/v1/admin/operator-invitations", "").await;
    let invitation = made["invitation_id"].as_str().unwrap();
    assert_record(
        "auth.admin.invitation_created",
        Level::Warn,
        &[invitation, "10.0.0.9"],
    );
    let code = made["code"].as_str().unwrap();
    assert!(!format!("{:?}", RECORDS.lock().unwrap()).contains(code));
}

async fn send_ok(router: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let (status, answer) = send(router, method, uri, body).await;
    assert!(status.is_success(), "{method} {uri}: {status} {answer}");
    (status, answer)
}
