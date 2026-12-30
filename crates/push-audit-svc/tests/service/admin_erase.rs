//! The erasure request: who may make it, when it is refused, and what it leaves in the trail.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use push_audit::AuditConfig;
use push_audit::record::trail::AccessAction;
use push_audit::retention::Policy;
use push_audit_svc::Trail;
use push_audit_svc::admin::{AdminActions, AdminState, Authenticator, FailureLimiter, router};
use push_audit_svc::config::AdminConfig;
use push_audit_svc::erasure::pg::PgDataKeys;
use push_audit_svc::erasure::request::Eraser;
use push_audit_svc::erasure::{DataKeys, KeyState, Month};
use push_audit_svc::hot::schema::HotRoles;
use push_auth_core::entra::testing::{KEY_A, StubOpenId, TENANT, sign};
use push_blob::keys::LocalKeyWrapper;
use push_credentials::TokenDigests;
use serde_json::{Value, json};
use sqlx::Connection;
use tower::ServiceExt;
use uuid::Uuid;

use crate::admin_pg::{access_rows, pg_access, trail_admin};
use crate::common::memory;
use crate::hot_world::HotWorld;
use crate::world::World;

const TOKEN: &str = "an-operator-token-of-at-least-32-characters";
const ADMIN_OBJECT: &str = "55555555-0000-4000-8000-000000000005";

struct Server {
    state: AdminState,
    stub: StubOpenId,
}

async fn server(actions: Arc<dyn AdminActions>) -> Server {
    let stub = StubOpenId::start().await;
    let mut entra = stub.settings();
    entra.required_role = Some("Audit.Admin".into());
    let config = AdminConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        tokens: Some(TokenDigests::new(TOKEN, None)),
        entra: Some(entra),
        token_disabled: false,
    };
    let state = AdminState {
        auth: Arc::new(Authenticator::new(&config).unwrap()),
        limiter: Arc::new(FailureLimiter::new(10, std::time::Duration::from_secs(60))),
        actions,
    };
    Server { state, stub }
}

async fn erase(state: &AdminState, bearer: &str, body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/v1/audit/erasures")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let peer: SocketAddr = "192.0.2.77:5000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn request_body(subject: Uuid) -> Value {
    json!({ "subject": subject, "reason": "erasure_request" })
}

async fn outbox_kinds(world: &World, kind: &str) -> Vec<Value> {
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload FROM messaging.audit_outbox WHERE kind = $1 ORDER BY id",
    )
    .bind(kind)
    .fetch_all(&world.owner)
    .await
    .unwrap();
    payloads
        .iter()
        .map(|payload| serde_json::from_str(payload).unwrap())
        .collect()
}

#[tokio::test]
async fn a_caller_without_the_audit_role_is_forbidden() {
    let server = server(Arc::new(NoActions)).await;
    let mut claims = server.stub.user_claims(TENANT, ADMIN_OBJECT);
    claims["roles"] = json!([]);
    let token = sign(KEY_A, &claims);

    let (status, body) = erase(&server.state, &token, request_body(Uuid::from_u128(1))).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden");
}

struct NoActions;

#[async_trait::async_trait]
impl AdminActions for NoActions {
    async fn status(
        &self,
        _: &push_audit_svc::access::AdminActor,
    ) -> Result<push_audit_svc::status::Status, push_audit_svc::admin::ActionError> {
        unreachable!("not asked")
    }

    async fn export(
        &self,
        _: &push_audit_svc::access::AdminActor,
        _: push_audit_svc::admin::ExportInput,
    ) -> Result<push_audit_svc::admin::ExportDone, push_audit_svc::admin::ActionError> {
        unreachable!("not asked")
    }

    async fn load(
        &self,
        _: &push_audit_svc::access::AdminActor,
        _: push_audit_svc::admin::LoadInput,
    ) -> Result<push_audit_svc::admin::LoadDone, push_audit_svc::admin::ActionError> {
        unreachable!("not asked")
    }
}

#[tokio::test]
async fn an_erasure_is_refused_while_erasure_is_off_or_a_hold_is_on() {
    let world = World::new().await;
    let memory = memory();
    let directory = tempfile::tempdir().unwrap();
    let hot = HotWorld::new().await;
    let keys = Arc::new(PgDataKeys::new(&hot.connector(), &hot.roles, wrapper()));
    let eraser = Eraser::new(keys, Trail::of(&AuditConfig::default()));
    let mut off = trail_admin(&world, &memory, directory.path(), pg_access(&world));
    let mut held = trail_admin(&world, &memory, directory.path(), pg_access(&world));
    held.eraser = Some(eraser);
    held.retention = Policy::new(&retention_held());
    off.eraser = None;

    let (status_off, body_off) = {
        let server = server(Arc::new(off)).await;
        erase(&server.state, TOKEN, request_body(Uuid::from_u128(1))).await
    };
    let (status_held, body_held) = {
        let server = server(Arc::new(held)).await;
        erase(&server.state, TOKEN, request_body(Uuid::from_u128(1))).await
    };

    assert_eq!(
        (status_off, body_off["error"].as_str()),
        (StatusCode::CONFLICT, Some("erasure_off"))
    );
    assert_eq!(
        (status_held, body_held["error"].as_str()),
        (StatusCode::CONFLICT, Some("legal_hold"))
    );
    assert!(access_rows(&world).await.is_empty());
}

fn retention_held() -> push_audit::Retention {
    push_audit::Retention {
        days: Some(365),
        deleted_account_days: Some(365),
        legal_hold: true,
    }
}

fn wrapper() -> Arc<LocalKeyWrapper> {
    Arc::new(LocalKeyWrapper::from_keys([4; 32], None))
}

#[tokio::test]
async fn an_erasure_destroys_the_keys_and_queues_one_record_even_after_a_retry() {
    let world = World::new().await;
    let memory = memory();
    let directory = tempfile::tempdir().unwrap();
    let hot = HotWorld::new().await;
    let keys = Arc::new(PgDataKeys::new(
        &hot.connector(),
        &HotRoles::default(),
        wrapper(),
    ));
    let subject = Uuid::from_u128(7);
    let month = Month::of(push_audit::record::Day(chrono::Utc::now().date_naive()));
    let (id, _) = keys.current(subject, month).await.unwrap();
    let mut admin = trail_admin(&world, &memory, directory.path(), pg_access(&world));
    admin.eraser = Some(Eraser::new(
        keys.clone(),
        Trail::of(&AuditConfig::default()),
    ));
    let server = server(Arc::new(admin)).await;

    let (first, body) = erase(&server.state, TOKEN, request_body(subject)).await;
    let (again, repeated) = erase(&server.state, TOKEN, request_body(subject)).await;

    assert_eq!(first, StatusCode::OK, "{body}");
    assert_eq!(body["months"], json!([month.to_string()]));
    assert_eq!(body["recorded"], 1);
    assert_eq!(again, StatusCode::OK);
    assert_eq!(repeated["months"], json!([]));
    assert_eq!(repeated["recorded"], 0);
    let destroyed = outbox_kinds(&world, "keys.destroyed").await;
    assert_eq!(destroyed.len(), 1);
    assert_eq!(destroyed[0]["payload"]["subject"], subject.to_string());
    assert_eq!(destroyed[0]["payload"]["reason"], "erasure_request");
    assert!(matches!(
        keys.find(&id).await.unwrap(),
        KeyState::Destroyed { .. }
    ));
    let accesses = access_rows(&world).await;
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0]["payload"]["action"], json!(AccessAction::Erase));
    assert_eq!(
        accesses[0]["payload"]["target"],
        format!("subject:{subject}")
    );
}

#[tokio::test]
async fn a_destruction_whose_record_failed_is_queued_by_the_next_request() {
    let world = World::new().await;
    let memory = memory();
    let directory = tempfile::tempdir().unwrap();
    let hot = HotWorld::new().await;
    let keys = Arc::new(PgDataKeys::new(
        &hot.connector(),
        &HotRoles::default(),
        wrapper(),
    ));
    let subject = Uuid::from_u128(8);
    let month = Month::of(push_audit::record::Day(chrono::Utc::now().date_naive()));
    keys.current(subject, month).await.unwrap();
    keys.destroy(
        subject,
        month,
        &BTreeSet::new(),
        &"erasure_request".parse().unwrap(),
    )
    .await
    .unwrap();
    let mut admin = trail_admin(&world, &memory, directory.path(), pg_access(&world));
    admin.eraser = Some(Eraser::new(keys, Trail::of(&AuditConfig::default())));
    let server = server(Arc::new(admin)).await;

    let (status, body) = erase(&server.state, TOKEN, request_body(Uuid::from_u128(9))).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["recorded"], 1);
    assert_eq!(outbox_kinds(&world, "keys.destroyed").await.len(), 1);
}

#[tokio::test]
async fn two_writers_of_one_pending_destruction_queue_one_record() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let keys = Arc::new(PgDataKeys::new(
        &hot.connector(),
        &HotRoles::default(),
        wrapper(),
    ));
    let subject = Uuid::from_u128(11);
    let month = Month::of(push_audit::record::Day(chrono::Utc::now().date_naive()));
    keys.current(subject, month).await.unwrap();
    keys.destroy(
        subject,
        month,
        &BTreeSet::new(),
        &"erasure_request".parse().unwrap(),
    )
    .await
    .unwrap();
    let eraser = Eraser::new(keys, Trail::of(&AuditConfig::default()));
    let mut first = sqlx::PgConnection::connect(&world.drain_url).await.unwrap();
    let mut second = sqlx::PgConnection::connect(&world.drain_url).await.unwrap();

    let (one, two) = tokio::join!(
        eraser.record_pending(&mut first),
        eraser.record_pending(&mut second)
    );

    assert_eq!(one.unwrap() + two.unwrap(), 1);
    assert_eq!(outbox_kinds(&world, "keys.destroyed").await.len(), 1);
}
