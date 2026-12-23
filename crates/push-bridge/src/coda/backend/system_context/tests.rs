use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::backend::{Backend, ContactId, ContactInfo, PermissionMode, StartOptions};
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

#[tokio::test]
async fn a_session_resumed_in_the_same_process_carries_the_line_and_is_the_one_updated() {
    let mut setup = setup();
    let mut fake = setup.start(true, false).await;
    let backend = Arc::clone(&setup.backend);
    let options = StartOptions {
        folder: "/work/a".into(),
        session: Some("s-2".into()),
        permission_mode: PermissionMode::Default,
        restore: false,
        recorded: true,
    };
    let start = tokio::spawn(async move { backend.start(options).await });
    let (id, params) = within(fake.expect("initialize")).await;
    assert_eq!(
        params["systemContext"],
        json!([{ "key": "push.audit", "text": AUDIT_LINE }])
    );
    // The change comes while `initialize` is in flight: it must wait for the new id.
    setup.backend.set_recorded(false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut result = result_with(true);
    result["sessionId"] = json!("s-2");
    fake.respond(&id, result).await;
    within(start).await.unwrap().unwrap();
    let (id, params) = within(fake.expect("session/setSystemContext")).await;
    assert_eq!(params["sessionId"], "s-2");
    assert!(params["text"].is_null());
    fake.respond(&id, json!({ "ok": true, "keys": [] })).await;
}

#[tokio::test]
async fn the_first_recorded_contact_widens_the_line() {
    let mut setup = setup();
    let mut fake = setup.start(true, false).await;
    let backend = Arc::clone(&setup.backend);
    let info = ContactInfo {
        recorded: true,
        ..ContactInfo::default()
    };
    let prompt = tokio::spawn(async move {
        let taken = oneshot::channel().0;
        backend
            .contact_prompt(ContactId("u-1".into()), info, "hi", taken)
            .await
    });
    let mut widened = false;
    for _ in 0..2 {
        let (id, method, params) = within(fake.request()).await;
        if method == "session/setSystemContext" {
            assert_eq!(params["text"], SOME_RECORDED_LINE);
            widened = true;
            fake.respond(&id, json!({ "ok": true, "keys": [] })).await;
        } else {
            fake.respond(&id, json!({})).await;
        }
    }
    assert!(widened);
    within(prompt).await.unwrap().unwrap();
}
