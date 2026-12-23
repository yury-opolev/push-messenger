use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::backend::{Backend, PermissionMode, StartOptions};
use crate::coda::testing::{FakeCoda, FakeLauncher};

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap()
}

struct Setup {
    backend: Arc<CodaBackend>,
    fakes: mpsc::UnboundedReceiver<FakeCoda>,
}

fn setup() -> Setup {
    let (launcher, fakes) = FakeLauncher::new();
    let (events, _) = mpsc::unbounded_channel();
    let backend = Arc::new(CodaBackend::with_launcher(launcher, events));
    Setup { backend, fakes }
}

fn result_with(capable: bool) -> Value {
    let mut result = FakeCoda::initialize_result("s-1");
    if capable {
        result["capabilities"][CAPABILITY] = json!({ "supported": true });
    }
    result
}

impl Setup {
    /// Starts a Coda that advertises the capability or not; answers its first calls.
    async fn start(&mut self, capable: bool, recorded: bool) -> FakeCoda {
        let backend = Arc::clone(&self.backend);
        let options = StartOptions {
            folder: "/work/a".into(),
            session: None,
            permission_mode: PermissionMode::Default,
            restore: false,
            recorded,
        };
        let start = tokio::spawn(async move { backend.start(options).await });
        let mut fake = within(self.fakes.recv()).await.unwrap();
        let (id, _) = within(fake.expect("initialize")).await;
        fake.respond(&id, result_with(capable)).await;
        if capable {
            expect_line(&mut fake, recorded).await;
        }
        within(start).await.unwrap().unwrap();
        fake
    }
}

async fn expect_line(fake: &mut FakeCoda, recorded: bool) {
    let (id, params) = within(fake.expect("session/setSystemContext")).await;
    assert_eq!(params["sessionId"], "s-1");
    assert_eq!(params["key"], "push.audit");
    if recorded {
        assert_eq!(params["text"], AUDIT_LINE);
    } else {
        assert!(params["text"].is_null());
    }
    fake.respond(&id, json!({ "ok": true, "keys": [] })).await;
}

#[tokio::test]
async fn a_coda_without_the_capability_is_sent_nothing() {
    let mut setup = setup();
    let mut fake = setup.start(false, true).await;
    setup.backend.set_recorded(false);
    setup.backend.set_recorded(true);
    let backend = Arc::clone(&setup.backend);
    let prompt = tokio::spawn(async move { backend.prompt("hi").await });
    let (id, method, _) = within(fake.request()).await;
    assert_eq!(method, "session/prompt");
    fake.respond(&id, json!({})).await;
    within(prompt).await.unwrap().unwrap();
}

#[tokio::test]
async fn every_start_sets_or_removes_the_line_again() {
    let mut setup = setup();
    let fake = setup.start(true, true).await;
    fake.exit("gone");
    setup.start(true, false).await;
}

#[tokio::test]
async fn a_change_of_the_flag_sets_the_line_and_then_removes_it() {
    let mut setup = setup();
    let mut fake = setup.start(true, false).await;
    setup.backend.set_recorded(true);
    expect_line(&mut fake, true).await;
    setup.backend.set_recorded(false);
    expect_line(&mut fake, false).await;
}

#[tokio::test]
async fn a_refused_line_leaves_the_session_working() {
    let mut setup = setup();
    let mut fake = setup.start(true, false).await;
    setup.backend.set_recorded(true);
    let (id, _) = within(fake.expect("session/setSystemContext")).await;
    fake.respond_error(&id, -32602, "invalid").await;
    let backend = Arc::clone(&setup.backend);
    let prompt = tokio::spawn(async move { backend.prompt("hi").await });
    let (id, params) = within(fake.expect("session/prompt")).await;
    assert!(params["text"].as_str().unwrap().ends_with("hi"));
    fake.respond(&id, json!({})).await;
    within(prompt).await.unwrap().unwrap();
}
