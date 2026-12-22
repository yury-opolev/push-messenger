//! What the audit trail may see of an MCP request that really passes through the manager.

use std::sync::Mutex as StdMutex;

use super::*;
use crate::runtime::audit::{McpObserver, McpOutcome, McpSeen};

#[derive(Default)]
struct Recorder(StdMutex<Vec<McpSeen>>);

impl McpObserver for Recorder {
    fn seen(&self, seen: McpSeen) {
        self.0.lock().unwrap().push(seen);
    }
}

impl Recorder {
    fn all(&self) -> Vec<McpSeen> {
        self.0.lock().unwrap().clone()
    }
}

async fn observed(s: &Server, recorder: Arc<Recorder>) -> Arc<Manager> {
    let m = Manager::start_observed(
        vec![config(&s.fake)],
        Arc::new(MemoryStore::default()),
        Arc::new(TestBrowser::default()),
        recorder,
    )
    .await
    .unwrap();
    wait_state(&m, State::NeedsSignIn).await;
    m.action("notes", Action::SignIn).await.unwrap();
    m
}

/// Serves `message` as an adapter of bridge `instance` would, and waits for its answer.
async fn serve(m: &Arc<Manager>, session: Arc<AdapterSession>, message: Value) -> Option<Value> {
    let (reply, mut answers) = mpsc::channel(16);
    let connection = m.connections["notes"].clone();
    m.serve_request(AdapterRequest {
        connection,
        session,
        message,
        reply,
        start_events: false,
    })
    .await;
    answers.try_recv().ok()
}

fn call(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":"search",
        "arguments":{"query":"weekly report","token":"UPSTREAM_SECRET","ratio":0.5}
    }})
}

fn session_of(instance: &str) -> Arc<AdapterSession> {
    Arc::new(AdapterSession {
        instance: Some(instance.to_owned()),
        ..AdapterSession::default()
    })
}

#[tokio::test]
async fn a_tool_call_is_seen_with_the_host_redacted_arguments_and_the_bridge() {
    let s = server().await;
    let recorder = Arc::new(Recorder::default());
    let m = observed(&s, recorder.clone()).await;
    let session = session_of("0011223344556677");
    serve(&m, session.clone(), initialize(1)).await.unwrap();

    let answer = serve(&m, session, call(2)).await.unwrap();

    assert!(answer.get("result").is_some());
    let seen = recorder.all();
    assert_eq!(seen.len(), 2, "the initialize and the call: {seen:?}");
    let call = &seen[1];
    let host = s.fake.base.trim_start_matches("http://");
    assert_eq!(call.destination, host);
    assert_eq!(call.instance.as_deref(), Some("0011223344556677"));
    assert_eq!(call.connection, "notes");
    assert_eq!(
        (call.method.as_str(), call.tool.as_deref()),
        ("tools/call", Some("search"))
    );
    assert_eq!(call.status, McpOutcome::Ok);
    assert_eq!(
        call.arguments,
        Some(json!({"query":"weekly report","token":"[redacted]","ratio":"0.5"}))
    );
    let text = serde_json::to_string(&seen).unwrap();
    assert!(
        !text.contains("UPSTREAM_SECRET") && !text.contains("/mcp"),
        "{text}"
    );
}

#[tokio::test]
async fn a_notification_is_not_a_call() {
    let s = server().await;
    let recorder = Arc::new(Recorder::default());
    let m = observed(&s, recorder.clone()).await;
    let session = session_of("0011223344556677");
    serve(&m, session.clone(), initialize(1)).await.unwrap();

    serve(
        &m,
        session,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;

    assert_eq!(recorder.all().len(), 1);
}

#[tokio::test]
async fn a_request_that_fails_is_seen_as_an_error() {
    let s = server().await;
    let recorder = Arc::new(Recorder::default());
    let m = observed(&s, recorder.clone()).await;
    let session = session_of("0011223344556677");
    *session.epoch.lock().unwrap() = Some(u64::MAX);

    let answer = serve(&m, session, call(2)).await.unwrap();

    assert!(answer.get("error").is_some());
    assert_eq!(recorder.all()[0].status, McpOutcome::Error);
}

#[tokio::test]
async fn a_request_cut_off_by_a_sign_out_is_seen_as_cancelled() {
    let s = server().await;
    let recorder = Arc::new(Recorder::default());
    let m = observed(&s, recorder.clone()).await;
    let epoch = lock(&m.connections["notes"].session).epoch.clone();
    epoch.cancel.cancel();

    serve(&m, session_of("0011223344556677"), call(2)).await;

    assert_eq!(recorder.all()[0].status, McpOutcome::Cancelled);
}
