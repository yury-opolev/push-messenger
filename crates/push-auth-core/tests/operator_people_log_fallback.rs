//! The operator routes for people when no `tracing` subscriber is set. `tracing` then
//! hands each event to the `log` crate, and builds the fields of the event for that
//! logger. A service that sets no subscriber runs that second copy of the fields. The lib
//! tests do not run it reliably: the first test that installs a subscriber turns it off for
//! the rest of the process. This file runs it: it is a test binary of its own, and it never
//! sets a subscriber. A real PostgreSQL is needed (Docker must be running).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderName, Request, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use push_auth_core::api::{Api, router};
use push_auth_core::limits::{Limits, MemoryCounter};
use push_auth_core::links::LinkSigner;
use push_auth_core::password::Passwords;
use push_auth_core::tokens::AccessTokens;
use push_auth_core::turn::Turn;
use push_auth_core::{
    AdminApi, Auth, AuthError, ContactPauses, JoinPolicy, NoAgentOwners, NoCalls, NoDirectory,
    NoTemplates, Settings, Signup, admin_router, migrate_database,
};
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
    auth: Auth,
    router: Router,
}

/// Sends every record of target `security` to [`RECORDS`], once for the whole binary.
fn install_recorder() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing::log::set_logger(&Recorder).expect("no other logger");
        tracing::log::set_max_level(LevelFilter::Info);
    });
}

async fn world(policy: JoinPolicy) -> World {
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
    let auth = Auth::new(pool.clone(), settings).with_join_policy(policy);
    let limits = Limits::new(Arc::new(MemoryCounter::default()));
    let router = admin_router(AdminApi::new(auth.clone(), limits, TOKEN));
    World {
        _container: container,
        pool,
        auth,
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

/// The one record that names `event` and `who`.
fn only_record(event: &str, who: &str) -> (Level, String) {
    let records = RECORDS.lock().unwrap();
    let found: Vec<&(Level, String)> = records
        .iter()
        .filter(|(_, text)| text.contains(event) && text.contains(who))
        .collect();
    assert_eq!(found.len(), 1, "{event} of {who} in {records:?}");
    found[0].clone()
}

fn assert_record(event: &str, level: Level, fields: &[&str]) {
    let (found, text) = only_record(event, fields[0]);
    assert_eq!(found, level, "{text}");
    for field in fields {
        assert!(text.contains(field), "{field} is not in {text}");
    }
    assert!(text.contains("actor=\"admin_token\""), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn every_operator_route_for_people_logs_to_the_log_crate_without_a_subscriber() {
    install_recorder();
    let world = world(JoinPolicy::Invite).await;
    let id = insert_person(&world.pool, "log_person").await;
    let who = format!("user_id={id}");
    let ip = "ip=10.0.0.9";
    let by_handle = json!({"handle": "log_person"}).to_string();
    let router = &world.router;

    let flag = json!({"handle": "log_person", "is_admin": true}).to_string();
    send_ok(router, "POST", "/v1/admin/users/admin", &flag).await;
    let changed = [
        &who,
        "old_value=false",
        "new_value=true",
        "selector=\"handle\"",
        ip,
    ];
    assert_record("auth.admin.admin_flag_changed", Level::Warn, &changed);

    send_ok(router, "GET", "/v1/admin/users/admin?handle=log_person", "").await;
    let read = [&who, "selector=\"handle\"", ip];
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
        &[&who, "selector=\"handle\"", ip],
    );

    let (_, made) = send_ok(router, "POST", "/v1/admin/operator-invitations", "").await;
    let invitation = made["invitation_id"].as_str().unwrap();
    assert_record(
        "auth.admin.invitation_created",
        Level::Warn,
        &[&format!("invitation_id={invitation}"), ip],
    );
    let code = made["code"].as_str().unwrap();
    assert!(!format!("{:?}", RECORDS.lock().unwrap()).contains(code));
}

async fn send_ok(router: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let (status, answer) = send(router, method, uri, body).await;
    assert!(status.is_success(), "{method} {uri}: {status} {answer}");
    (status, answer)
}

/// A person with a verified password account, a device and the admin flag: the access token.
async fn admin_token(world: &World) -> String {
    let (auth, email) = (&world.auth, "boss@example.com");
    let signup = Signup {
        email: email.to_owned(),
        password: "correct horse".to_owned(),
        handle: "boss".to_owned(),
        display_name: "Boss".to_owned(),
    };
    auth.signup(signup).await.unwrap();
    let link: String = sqlx::query_scalar(
        "SELECT payload->'params'->>'link' FROM auth.outbox WHERE kind = 'email.send' \
         AND payload->>'to' = $1",
    )
    .bind(email)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    auth.verify_email(link.split_once("?token=").unwrap().1)
        .await
        .unwrap();
    let registration = auth.login(email, "correct horse").await.unwrap().token;
    let device = Uuid::now_v7();
    let tokens = auth
        .register_device(&registration, device, "Phone", "ios")
        .await
        .unwrap();
    auth.set_admin_flag(tokens.user_id, true).await.unwrap();
    tokens.access_token
}

/// An enrolled agent of `owner` with one app identity, so its delete releases something.
async fn insert_agent(pool: &PgPool, owner: Uuid, handle: &str) -> Uuid {
    let agent = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account \
         (user_id, handle, display_name, kind, owner_user_id, email_verified_at) \
         VALUES ($1, $2, 'Agent', 'agent', $3, now())",
    )
    .bind(agent)
    .bind(handle)
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auth.external_identity (identity_id, provider, issuer, subject, user_id) \
         VALUES ($1, 'entra-app', 'tenant', $2, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(handle)
    .bind(agent)
    .execute(pool)
    .await
    .unwrap();
    agent
}

/// `DELETE path` on the public API as `token`, from the client IP 10.0.0.9.
async fn delete_as(public: &Router, path: &str, token: &str) -> StatusCode {
    let request = Request::builder()
        .method("DELETE")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("x-real-ip", "10.0.0.9")
        .body(Body::empty())
        .unwrap();
    public.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn deleting_an_agent_logs_to_the_log_crate_without_a_subscriber() {
    install_recorder();
    let world = world(JoinPolicy::Open).await;
    let owner = insert_person(&world.pool, "log_owner").await;
    let (by_operator, by_admin) = (
        insert_agent(&world.pool, owner, "operator_deleted").await,
        insert_agent(&world.pool, owner, "admin_deleted").await,
    );
    let operator_agent = format!("user_id={by_operator}");
    let owner_field = format!("owner_user_id={owner}");
    let ip = "ip=10.0.0.9";

    let body = json!({"user_id": by_operator}).to_string();
    send_ok(&world.router, "POST", "/v1/admin/users/delete-agent", &body).await;
    let deleted = [&operator_agent, &owner_field, "selector=\"user_id\"", ip];
    assert_record("auth.admin.agent_deleted", Level::Warn, &deleted);

    let public = router(Api {
        auth: world.auth.clone(),
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: Some(HeaderName::from_static("x-real-ip")),
        directory: Arc::new(NoDirectory),
        templates: Arc::new(NoTemplates),
        call_history: Arc::new(NoCalls),
        agent_owners: Arc::new(NoAgentOwners),
        push_subscriptions: Arc::new(push_auth_core::NoPushSubscriptions),
        turn: Arc::new(Turn::disabled()),
    });
    let token = admin_token(&world).await;
    let path = format!("/v1/admin/agents/{by_admin}");
    assert_eq!(
        delete_as(&public, &path, &token).await,
        StatusCode::NO_CONTENT
    );
    let admin_agent = format!("agent_id={by_admin}");
    let (level, text) = only_record("admin.agent.deleted", &admin_agent);
    assert_eq!(level, Level::Info, "{text}");
    for field in [&format!("owner_id={owner}"), "status=204", ip] {
        assert!(text.contains(field), "{field} is not in {text}");
    }
    let unknown = Uuid::now_v7();
    let missing = format!("/v1/admin/agents/{unknown}");
    assert_eq!(
        delete_as(&public, &missing, &token).await,
        StatusCode::NOT_FOUND
    );
    let (level, text) = only_record("admin.agent.deleted", &format!("agent_id={unknown}"));
    assert_eq!(level, Level::Warn, "{text}");
    assert!(text.contains("status=404"), "{text}");

    for agent in [by_operator, by_admin] {
        let who = format!("user_id={agent}");
        let (level, text) = only_record("auth.agent.identity_released", &who);
        assert_eq!(level, Level::Info, "{text}");
        assert!(text.contains(&owner_field), "{text}");
    }
    assert!(!format!("{:?}", RECORDS.lock().unwrap()).contains(&token));
}

/// Everybody's contact requests are paused.
#[derive(Debug)]
struct AllPaused;

#[async_trait::async_trait]
impl ContactPauses for AllPaused {
    async fn end(&self, _user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError> {
        Ok(DateTime::from_timestamp(1_790_000_000, 0))
    }
}

#[tokio::test]
async fn ending_a_contact_pause_logs_to_the_log_crate_without_a_subscriber() {
    install_recorder();
    let world = world(JoinPolicy::Open).await;
    let person = insert_person(&world.pool, "log_paused").await;
    let limits = Limits::new(Arc::new(MemoryCounter::default()));
    let admin = AdminApi::new(world.auth.clone(), limits, TOKEN);
    let router = admin_router(admin.with_contact_pauses(Arc::new(AllPaused)));

    let body = json!({"user_id": person}).to_string();
    send_ok(&router, "POST", "/v1/admin/users/end-contact-pause", &body).await;

    let user = format!("user_id={person}");
    let fields = [
        &user,
        "was_paused=true",
        "selector=\"user_id\"",
        "ip=10.0.0.9",
    ];
    assert_record("auth.admin.contact_pause_ended", Level::Warn, &fields);
}
