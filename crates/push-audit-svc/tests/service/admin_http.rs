//! The admin listener over HTTP: who is let in, what is refused and how it is logged.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use push_audit::Exports;
use push_audit::record::trail::AccessAction;
use push_audit_svc::access::{AccessEntry, AccessError, AccessLog, AdminActor};
use push_audit_svc::admin::{
    ActionError, AdminActions, AdminState, Authenticator, ExportDone, ExportInput, FailureLimiter,
    LoadDone, LoadInput, TrailAdmin, router,
};
use push_audit_svc::config::AdminConfig;
use push_audit_svc::export::package::{Describe, PackageMeta};
use push_audit_svc::export::report::ExportReport;
use push_audit_svc::export::run::Finished;
use push_audit_svc::hot::Hot;
use push_audit_svc::sink::S3Options;
use push_audit_svc::status::sources::LedgerSpan;
use push_audit_svc::status::{
    BridgeStatus, Families, SinkHealth, Status, StatusError, StatusInputs, StatusSettings,
    StatusSources, Tiers, build,
};
use push_auth_core::entra::testing::{API_CLIENT_ID, KEY_A, StubOpenId, TENANT, sign};
use push_credentials::TokenDigests;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::common::memory;

const TOKEN: &str = "an-operator-token-of-at-least-32-characters";
const ADMIN_OBJECT: &str = "55555555-0000-4000-8000-000000000005";

/// Actions that answer without a trail, and note who asked.
#[derive(Default)]
struct Canned {
    callers: Mutex<Vec<AdminActor>>,
}

fn done() -> ExportDone {
    let who = AdminActor {
        id: Uuid::nil(),
        session: "operator-token".into(),
        client_ip: None,
    };
    let filter = push_audit::record::trail::AccessFilter {
        conversation_id: None,
        actor: None,
        from_day: "2026-12-01".parse().unwrap(),
        to_day: "2026-12-02".parse().unwrap(),
    };
    let exports = Exports {
        allowed_targets: Vec::new(),
        expiry_days: 30,
        label: "Confidential".into(),
    };
    let describe = Describe {
        export_id: Uuid::from_u128(1),
        created_at: chrono::Utc::now(),
        requested_by: &who,
        filter: &filter,
        records: 0,
    };
    ExportDone {
        target: "/var/push-audit-exports/x".into(),
        finished: Finished {
            export_id: Uuid::from_u128(1),
            report: ExportReport::new(Vec::new(), None),
            package: PackageMeta::new(describe, &exports, Default::default()),
        },
    }
}

fn a_status() -> Status {
    build(&StatusInputs {
        config_version: "c0ffee".into(),
        settings: json!({}),
        quota_max_gb: 1,
        hot_max_gb: None,
        now: chrono::Utc::now(),
        sink: SinkHealth::default(),
        outbox_depth: 0,
        oldest_day: None,
        newest_day: None,
        archive_bytes: 0,
        finalized_in_window: Vec::new(),
        hot_days: None,
        lock: None,
        bridges: BridgeStatus::not_tracked(),
        families: Families::default(),
        tiers: Tiers::default(),
        copies: Default::default(),
        holds: Default::default(),
        retention: Default::default(),
    })
}

#[async_trait]
impl AdminActions for Canned {
    async fn status(&self, actor: &AdminActor) -> Result<Status, ActionError> {
        self.callers.lock().unwrap().push(actor.clone());
        Ok(a_status())
    }

    async fn export(&self, actor: &AdminActor, _: ExportInput) -> Result<ExportDone, ActionError> {
        self.callers.lock().unwrap().push(actor.clone());
        Ok(done())
    }

    async fn load(&self, actor: &AdminActor, _: LoadInput) -> Result<LoadDone, ActionError> {
        self.callers.lock().unwrap().push(actor.clone());
        Ok(LoadDone {
            loaded: Vec::new(),
            extended: Vec::new(),
            skipped: Vec::new(),
            busy: Vec::new(),
            expires_at: push_audit::record::Timestamp(chrono::Utc::now()),
        })
    }
}

struct Listener {
    state: AdminState,
    actions: Arc<Canned>,
    stub: StubOpenId,
}

async fn listener(token_disabled: bool) -> Listener {
    let stub = StubOpenId::start().await;
    let mut entra = stub.settings();
    entra.required_role = Some("Audit.Admin".into());
    let config = AdminConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        tokens: Some(TokenDigests::new(TOKEN, None)),
        entra: Some(entra),
        token_disabled,
    };
    let actions = Arc::new(Canned::default());
    let state = AdminState {
        auth: Arc::new(Authenticator::new(&config).unwrap()),
        limiter: Arc::new(FailureLimiter::new(10, std::time::Duration::from_secs(60))),
        actions: actions.clone(),
    };
    Listener {
        state,
        actions,
        stub,
    }
}

fn request(method: &str, path: &str, bearer: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(bearer) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let body = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = "192.0.2.77:5000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    request
}

async fn call(state: &AdminState, request: Request<Body>) -> (StatusCode, Value, Response) {
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json, Response::from_parts(parts, Body::empty()))
}

fn status_request(bearer: Option<&str>) -> Request<Body> {
    request("GET", "/v1/audit/status", bearer, None)
}

fn export_body() -> Value {
    json!({ "from": "2026-12-01", "to": "2026-12-02", "target": "/var/push-audit-exports/x" })
}

fn entra_token(stub: &StubOpenId, change: impl FnOnce(&mut Value)) -> String {
    let mut claims = stub.user_claims(TENANT, ADMIN_OBJECT);
    claims["roles"] = json!(["Audit.Admin"]);
    change(&mut claims);
    sign(KEY_A, &claims)
}

#[tokio::test]
async fn a_call_without_a_credential_is_unauthorized_and_does_nothing() {
    let server = listener(false).await;

    let (status, body, response) = call(&server.state, status_request(None)).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(server.actions.callers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_operator_token_reads_the_status_as_the_operator() {
    let server = listener(false).await;

    let (status, body, response) = call(&server.state, status_request(Some(TOKEN))).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["config_version"], "c0ffee");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let callers = server.actions.callers.lock().unwrap();
    assert_eq!(callers[0].session, "operator-token");
    assert_eq!(callers[0].client_ip.as_deref(), Some("192.0.2.77"));
}

#[tokio::test]
async fn a_wrong_token_is_unauthorized() {
    let server = listener(false).await;

    let (status, _, _) = call(&server.state, status_request(Some("not-the-token"))).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_entra_user_with_the_role_is_let_in_and_named_in_the_record() {
    let server = listener(false).await;
    let token = entra_token(&server.stub, |_| {});

    let (status, _, _) = call(&server.state, status_request(Some(&token))).await;

    assert_eq!(status, StatusCode::OK);
    let callers = server.actions.callers.lock().unwrap();
    assert_eq!(callers[0].id, Uuid::parse_str(ADMIN_OBJECT).unwrap());
    assert_eq!(callers[0].session, format!("entra:{TENANT}"));
}

#[tokio::test]
async fn an_entra_user_without_the_role_is_forbidden() {
    let server = listener(false).await;
    let token = entra_token(&server.stub, |claims| {
        claims["roles"] = json!(["Messenger.User"]);
    });

    let (status, body, _) = call(&server.state, status_request(Some(&token))).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden");
    assert!(server.actions.callers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_expired_token_and_one_for_another_audience_are_unauthorized() {
    let server = listener(false).await;
    let expired = entra_token(&server.stub, |claims| {
        claims["exp"] = json!(1_000_000_000);
        claims["nbf"] = json!(999_999_000);
    });
    let other = entra_token(&server.stub, |claims| {
        claims["aud"] = json!("99999999-0000-4000-8000-000000000009");
    });
    assert_ne!(API_CLIENT_ID, "99999999-0000-4000-8000-000000000009");

    for token in [expired, other] {
        let (status, _, _) = call(&server.state, status_request(Some(&token))).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn with_the_token_disabled_only_entra_is_let_in() {
    let server = listener(true).await;
    let entra = entra_token(&server.stub, |_| {});

    let (by_token, _, _) = call(&server.state, status_request(Some(TOKEN))).await;
    let (by_entra, _, _) = call(&server.state, status_request(Some(&entra))).await;

    assert_eq!(by_token, StatusCode::UNAUTHORIZED);
    assert_eq!(by_entra, StatusCode::OK);
}

#[tokio::test]
async fn ten_failures_from_one_address_block_it_even_with_the_right_token() {
    let server = listener(false).await;
    for _ in 0..10 {
        let (status, _, _) = call(&server.state, status_request(Some("wrong"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    let (status, body, _) = call(&server.state, status_request(Some(TOKEN))).await;

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"], "too_many_failures");
}

#[tokio::test]
async fn a_request_that_is_too_big_or_has_a_bad_day_is_refused_before_the_trail() {
    let server = listener(false).await;
    let post = |body: Value| request("POST", "/v1/audit/exports", Some(TOKEN), Some(body));
    let mut huge = export_body();
    huge["target"] = json!("x".repeat(5000));
    let mut bad_day = export_body();
    bad_day["from"] = json!("2026-02-30");
    let mut reversed = export_body();
    reversed["from"] = json!("2026-12-03");

    let (too_big, _, _) = call(&server.state, post(huge)).await;
    let (bad, body, _) = call(&server.state, post(bad_day)).await;
    let (backwards, _, _) = call(&server.state, post(reversed)).await;

    assert_eq!(too_big, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(bad, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_request");
    assert_eq!(backwards, StatusCode::BAD_REQUEST);
    assert!(server.actions.callers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_export_request_reaches_the_actions_and_answers_with_the_package() {
    let server = listener(false).await;

    let (status, body, _) = call(
        &server.state,
        request(
            "POST",
            "/v1/audit/exports",
            Some(TOKEN),
            Some(export_body()),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["target"], "/var/push-audit-exports/x");
    assert_eq!(body["package"]["label"], "Confidential");
    assert_eq!(body["report"]["complete"], true);
}

/// An access log that keeps what it was given.
#[derive(Default)]
struct Recording {
    entries: Mutex<Vec<AccessEntry>>,
}

#[async_trait]
impl AccessLog for Recording {
    async fn record(&self, entry: &AccessEntry) -> Result<(), AccessError> {
        self.entries.lock().unwrap().push(entry.clone());
        Ok(())
    }
}

struct NoSources;

#[async_trait]
impl StatusSources for NoSources {
    async fn sink_health(&self) -> Result<SinkHealth, StatusError> {
        Ok(SinkHealth::default())
    }

    async fn outbox_depth(&self) -> Result<i64, StatusError> {
        Ok(0)
    }

    async fn ledger_span(
        &self,
        _: i64,
        _: push_audit::record::Day,
    ) -> Result<LedgerSpan, StatusError> {
        Ok(LedgerSpan::default())
    }

    async fn hot_days(&self) -> Result<Option<Vec<push_audit_svc::hot::HotDay>>, StatusError> {
        Ok(None)
    }

    async fn archive_bytes(&self) -> Result<u64, StatusError> {
        Ok(0)
    }

    fn lock(&self) -> Option<push_audit_svc::status::LockSeen> {
        None
    }

    async fn bridges(&self) -> Result<BridgeStatus, StatusError> {
        Ok(BridgeStatus::not_tracked())
    }
}

fn trail_admin(access: Arc<Recording>) -> TrailAdmin {
    TrailAdmin {
        connector: push_store::Connector::from_url("postgres://nobody@127.0.0.1:1/none").unwrap(),
        stores: memory().stores,
        hot: Hot::none(),
        rehydrate: None,
        shard: 0,
        exports: Exports {
            allowed_targets: vec!["/var/push-audit-exports".into()],
            expiry_days: 30,
            label: "Confidential".into(),
        },
        forbidden: vec!["file:///var/push-audit-exports/archive".into()],
        s3: S3Options::default(),
        access,
        status: StatusSettings {
            config_version: "c0ffee".into(),
            settings: json!({}),
            quota_max_gb: 1,
            hot_max_gb: None,
            hot_window_days: 3,
            lifecycle: Default::default(),
        },
        sources: Arc::new(NoSources),
        permits: TrailAdmin::permits(),
        keys: None,
        eraser: None,
        retention: push_audit::retention::Policy::new(&Default::default()),
    }
}

#[tokio::test]
async fn a_target_outside_the_allow_list_is_refused_and_leaves_no_access_record() {
    let mut server = listener(false).await;
    let access = Arc::new(Recording::default());
    server.state.actions = Arc::new(trail_admin(access.clone()));

    for target in [
        "/var/elsewhere",
        "s3://bucket/x",
        "/var/push-audit-exports/../x",
    ] {
        let mut body = export_body();
        body["target"] = json!(target);

        let (status, body, _) = call(
            &server.state,
            request("POST", "/v1/audit/exports", Some(TOKEN), Some(body)),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{target}");
        assert!(
            body["error"].as_str().unwrap().starts_with("target_"),
            "{target}"
        );
    }
    assert!(access.entries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_status_is_recorded_as_an_access_before_it_is_answered() {
    let mut server = listener(false).await;
    let access = Arc::new(Recording::default());
    server.state.actions = Arc::new(trail_admin(access.clone()));

    let (status, body, _) = call(&server.state, status_request(Some(TOKEN))).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["immutability"]["state"], "unverified");
    let entries = access.entries.lock().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action, AccessAction::Status);
    assert_eq!(entries[0].actor.session, "operator-token");
}

/// Collects what the `security` target logs.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'writer> tracing_subscriber::fmt::MakeWriter<'writer> for Captured {
    type Writer = Captured;

    fn make_writer(&'writer self) -> Captured {
        self.clone()
    }
}

/// How an action fails, and the code that the caller sees.
type Reason = (fn() -> ActionError, &'static str);

/// Actions that fail the way a trail does when it cannot do what was asked.
struct Failing(fn() -> ActionError);

#[async_trait]
impl AdminActions for Failing {
    async fn status(&self, _: &AdminActor) -> Result<Status, ActionError> {
        Err((self.0)())
    }

    async fn export(&self, _: &AdminActor, _: ExportInput) -> Result<ExportDone, ActionError> {
        Err((self.0)())
    }

    async fn load(&self, _: &AdminActor, _: LoadInput) -> Result<LoadDone, ActionError> {
        Err((self.0)())
    }
}

#[tokio::test]
async fn a_trail_that_cannot_do_it_answers_503_without_its_reason() {
    let mut server = listener(false).await;
    let reasons: [Reason; 2] = [
        (|| ActionError::Busy, "busy"),
        (
            || ActionError::Unavailable("the secret store at host-x is down".into()),
            "unavailable",
        ),
    ];

    for (failure, code) in reasons {
        server.state.actions = Arc::new(Failing(failure));
        let post = request(
            "POST",
            "/v1/audit/exports",
            Some(TOKEN),
            Some(export_body()),
        );

        let (status, body, _) = call(&server.state, status_request(Some(TOKEN))).await;
        let (exported, _, _) = call(&server.state, post).await;

        assert_eq!(
            (status, exported),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                StatusCode::SERVICE_UNAVAILABLE
            )
        );
        assert_eq!(body["error"], code);
        assert!(!body.to_string().contains("host-x"));
    }
}

#[tokio::test]
async fn entra_keys_that_cannot_be_had_answer_503_and_do_not_count_as_failures() {
    let server = listener(false).await;
    let token = entra_token(&server.stub, |_| {});
    server.stub.set_failing(true);

    for _ in 0..12 {
        let (status, body, _) = call(&server.state, status_request(Some(&token))).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "unavailable");
    }
    server.stub.set_failing(false);
    let (recovered, _, _) = call(&server.state, status_request(Some(TOKEN))).await;
    assert_eq!(recovered, StatusCode::OK);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_refused_after_the_caller_is_checked() {
    let server = listener(false).await;
    let mut plain = request("POST", "/v1/audit/exports", Some(TOKEN), None);
    *plain.body_mut() = Body::from("from=2026-12-01");
    plain
        .headers_mut()
        .insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
    let anonymous = request("POST", "/v1/audit/exports", None, Some(export_body()));

    let (refused, body, _) = call(&server.state, plain).await;
    let (unauthorized, _, _) = call(&server.state, anonymous).await;

    assert_eq!(refused, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["error"], "invalid_request");
    assert_eq!(unauthorized, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn when_two_exports_already_run_a_third_is_busy() {
    let mut server = listener(false).await;
    let mut busy = trail_admin(Arc::new(Recording::default()));
    busy.permits = tokio::sync::Semaphore::new(0);
    server.state.actions = Arc::new(busy);

    let (status, body, _) = call(
        &server.state,
        request(
            "POST",
            "/v1/audit/exports",
            Some(TOKEN),
            Some(export_body()),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "busy");
}
/// Actions whose export takes a while, and notes that it ran to its end.
#[derive(Default)]
struct Slow {
    finished: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl AdminActions for Slow {
    async fn status(&self, _: &AdminActor) -> Result<Status, ActionError> {
        Ok(a_status())
    }

    async fn export(&self, _: &AdminActor, _: ExportInput) -> Result<ExportDone, ActionError> {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        self.finished
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(done())
    }

    async fn load(&self, _: &AdminActor, _: LoadInput) -> Result<LoadDone, ActionError> {
        Err(ActionError::Busy)
    }
}

#[tokio::test]
async fn an_export_runs_to_its_end_when_the_caller_hangs_up() {
    let mut server = listener(false).await;
    let slow = Arc::new(Slow::default());
    server.state.actions = slow.clone();
    let post = request(
        "POST",
        "/v1/audit/exports",
        Some(TOKEN),
        Some(export_body()),
    );

    let hung_up = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        call(&server.state, post),
    )
    .await;

    assert!(hung_up.is_err(), "the caller gave up before the answer");
    assert!(!slow.finished.load(std::sync::atomic::Ordering::SeqCst));
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(slow.finished.load(std::sync::atomic::Ordering::SeqCst));
}

/// The log of the whole test binary. A subscriber for each test would race on the callsites'
/// cached interest, so one is installed for good and tests look for their own lines.
fn log() -> &'static Captured {
    static LOG: std::sync::OnceLock<Captured> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        captured
    })
}

#[tokio::test]
async fn a_refusal_writes_one_security_line_without_the_credential() {
    let captured = log();
    let server = listener(false).await;
    let mut wrong = status_request(Some("a-secret-looking-wrong-token"));
    let peer: SocketAddr = "192.0.2.78:5000".parse().unwrap();
    wrong.extensions_mut().insert(ConnectInfo(peer));

    call(&server.state, wrong).await;

    let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<_> = logged
        .lines()
        .filter(|line| line.contains("audit.admin.refused") && line.contains("192.0.2.78"))
        .collect();
    assert_eq!(lines.len(), 1, "{logged}");
    assert!(lines[0].contains("security"));
    assert!(lines[0].contains("reason"));
    assert!(!logged.contains("a-secret-looking-wrong-token"));
}

#[tokio::test]
async fn a_load_request_is_checked_then_reaches_the_actions_and_a_cap_refusal_is_400() {
    let mut server = listener(false).await;
    let load = |body: Value| request("POST", "/v1/audit/loads", Some(TOKEN), Some(body));
    let days = json!({ "from": "2026-12-01", "to": "2026-12-02" });

    let (unauthorized, _, _) = call(
        &server.state,
        request("POST", "/v1/audit/loads", None, Some(days.clone())),
    )
    .await;
    let (reversed, _, _) = call(
        &server.state,
        load(json!({ "from": "2026-12-03", "to": "2026-12-02" })),
    )
    .await;
    let (status, body, _) = call(&server.state, load(days.clone())).await;
    server.state.actions = Arc::new(Failing(|| {
        ActionError::LoadTooLarge(push_audit_svc::hot::rehydrate::TooLarge { needed: 9, cap: 1 })
    }));
    let (too_large, refused, _) = call(&server.state, load(days)).await;

    assert_eq!(unauthorized, StatusCode::UNAUTHORIZED);
    assert_eq!(reversed, StatusCode::BAD_REQUEST);
    assert_eq!(status, StatusCode::OK);
    assert!(body["expires_at"].is_string());
    assert_eq!(too_large, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error"], "load_too_large");
    assert_eq!(server.actions.callers.lock().unwrap().len(), 1);
}
