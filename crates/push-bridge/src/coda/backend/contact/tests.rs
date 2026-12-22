use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::*;
use crate::backend::{Backend, ContactId, ContactInfo, PermissionMode, StartOptions};
use crate::coda::testing::{FakeCoda, FakeLauncher};

const LONG: Duration = Duration::from_secs(5);
const BUSY: &str = "busy: a turn is already running";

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
fn send(
    backend: &Arc<CodaBackend>,
) -> (oneshot::Receiver<()>, JoinHandle<Result<(), BackendError>>) {
    let (taken, dropped) = oneshot::channel();
    let backend = Arc::clone(backend);
    let prompt = tokio::spawn(async move {
        let contact = ContactId("u-1".into());
        let info = ContactInfo::default();
        backend.contact_prompt(contact, info, "hi", taken).await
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
    prompt.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_text_for_a_busy_coda_is_taken_when_the_steer_is() {
    let (backend, mut fake) = running().await;
    let (mut taken, prompt) = send(&backend);
    let (id, _) = fake.expect("session/prompt").await;
    fake.respond_error(&id, -32603, BUSY).await;
    let (id, _) = fake.expect("session/steer").await;
    assert!(!is_taken(&mut taken).await);
    fake.respond(&id, json!({"ok": true})).await;
    assert!(tokio::time::timeout(LONG, &mut taken).await.is_ok());
    prompt.await.unwrap().unwrap();
}

/// Coda refuses the prompt as busy, and then the steer for `reason`.
async fn refuse(fake: &mut FakeCoda, reason: &str) {
    let (id, _) = within(fake.expect("session/prompt")).await;
    fake.respond_error(&id, -32603, BUSY).await;
    let (id, _) = within(fake.expect("session/steer")).await;
    let refusal = json!({"ok": false, "rejectedReason": reason});
    fake.respond(&id, refusal).await;
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(LONG, future).await.expect("in time")
}

#[tokio::test]
async fn a_text_that_finds_the_turn_just_over_is_a_prompt_again() {
    let (backend, mut fake) = running().await;
    let (mut taken, prompt) = send(&backend);
    refuse(&mut fake, "noActiveTurn").await;
    let (id, _) = within(fake.expect("session/prompt")).await;
    assert!(!is_taken(&mut taken).await);
    fake.respond(&id, json!({})).await;
    within(prompt).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_text_waits_a_moment_for_a_turn_that_is_ending() {
    let (backend, mut fake) = running().await;
    let (_taken, prompt) = send(&backend);
    refuse(&mut fake, "turnEnding").await;
    let refused_at = Instant::now();
    let (id, _) = within(fake.expect("session/prompt")).await;
    assert!(refused_at.elapsed() >= TURN_ENDING_WAIT / 2);
    fake.respond(&id, json!({})).await;
    within(prompt).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_steer_refused_for_another_reason_is_not_tried_again() {
    let (backend, mut fake) = running().await;
    let (_taken, prompt) = send(&backend);
    refuse(&mut fake, "tooLong").await;
    let error = within(prompt).await.unwrap().unwrap_err();
    assert_eq!(error.method, "session/steer");
    assert!(error.message.contains("tooLong"), "{error:?}");
}

#[tokio::test]
async fn a_text_fails_when_coda_stays_busy() {
    let (backend, mut fake) = running().await;
    let (_taken, prompt) = send(&backend);
    for _ in 0..3 {
        refuse(&mut fake, "noActiveTurn").await;
    }
    let error = within(prompt).await.unwrap().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Busy);
    assert_eq!(error.message, "Coda stayed busy");
}
