use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::*;
use crate::backend::{Backend, ContactId, ContactInfo, PermissionMode, StartOptions};
use crate::coda::testing::{FakeCoda, FakeLauncher};

const LONG: Duration = Duration::from_secs(5);

async fn running() -> (Arc<CodaBackend>, FakeCoda) {
    let (launcher, mut fakes) = FakeLauncher::new();
    let (events, _) = mpsc::unbounded_channel();
    let backend = Arc::new(CodaBackend::with_launcher(launcher, events));
    let starting = Arc::clone(&backend);
    let start = tokio::spawn(async move {
        let options = StartOptions {
            folder: "/work/a".into(),
            session: None,
            permission_mode: PermissionMode::Default,
            restore: false,
            recorded: false,
        };
        starting.start(options).await
    });
    let mut fake = fakes.recv().await.unwrap();
    fake.handshake("s-1").await;
    start.await.unwrap().unwrap();
    (backend, fake)
}

/// Sends a contact's text: when it is taken, and its end.
fn send(backend: &Arc<CodaBackend>) -> (oneshot::Receiver<()>, JoinHandle<()>) {
    let (taken, dropped) = oneshot::channel();
    let backend = Arc::clone(backend);
    let prompt = tokio::spawn(async move {
        let contact = ContactId("u-1".into());
        let info = ContactInfo::default();
        backend
            .contact_prompt(contact, info, "hi", taken)
            .await
            .unwrap();
    });
    (dropped, prompt)
}

async fn is_taken(dropped: &mut oneshot::Receiver<()>) -> bool {
    let soon = Duration::from_millis(50);
    tokio::time::timeout(soon, dropped).await.is_ok()
}

#[tokio::test]
async fn a_prompt_is_taken_when_its_turn_starts() {
    let (backend, mut fake) = running().await;
    let (mut taken, prompt) = send(&backend);
    let (id, _) = fake.expect("session/prompt").await;
    assert!(!is_taken(&mut taken).await);
    let turn = json!({"turnId": "t1", "phase": "preparing"});
    fake.notify("event/activity", turn).await;
    assert!(tokio::time::timeout(LONG, &mut taken).await.is_ok());
    assert!(!prompt.is_finished());
    fake.respond(&id, json!({})).await;
    prompt.await.unwrap();
}

#[tokio::test]
async fn a_text_for_a_busy_coda_is_taken_when_the_steer_is() {
    let (backend, mut fake) = running().await;
    let (mut taken, prompt) = send(&backend);
    let (id, _) = fake.expect("session/prompt").await;
    let busy = "busy: a turn is already running";
    fake.respond_error(&id, -32603, busy).await;
    let (id, _) = fake.expect("session/steer").await;
    assert!(!is_taken(&mut taken).await);
    fake.respond(&id, json!({"ok": true})).await;
    assert!(tokio::time::timeout(LONG, &mut taken).await.is_ok());
    prompt.await.unwrap();
}
