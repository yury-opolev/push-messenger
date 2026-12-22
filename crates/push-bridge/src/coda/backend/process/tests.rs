//! When a start takes a new Coda process, and what goes with it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::backend::{
    Backend, BackendCommand, BackendError, BackendEvent, ContactId, ContactInfo, ErrorKind,
    PermissionMode, StartOptions, Started,
};
use crate::coda::CodaBackend;
use crate::coda::testing::{FakeCoda, FakeLauncher};

struct Harness {
    backend: Arc<CodaBackend>,
    events: mpsc::UnboundedReceiver<BackendEvent>,
    launcher: Arc<FakeLauncher>,
    fakes: mpsc::UnboundedReceiver<FakeCoda>,
}

impl Harness {
    fn new() -> Self {
        let (launcher, fakes) = FakeLauncher::new();
        let (sender, events) = mpsc::unbounded_channel();
        Self {
            backend: Arc::new(CodaBackend::with_launcher(launcher.clone(), sender)),
            events,
            launcher,
            fakes,
        }
    }

    fn start(&self, session: Option<&str>) -> JoinHandle<Result<Started, BackendError>> {
        let backend = Arc::clone(&self.backend);
        let options = StartOptions {
            folder: PathBuf::from("/work"),
            session: session.map(str::to_owned),
            permission_mode: PermissionMode::Default,
            restore: false,
            recorded: false,
        };
        tokio::spawn(async move { backend.start(options).await })
    }

    /// The next process.
    async fn coda(&mut self) -> FakeCoda {
        tokio::time::timeout(Duration::from_secs(5), self.fakes.recv())
            .await
            .expect("a new process")
            .unwrap()
    }

    /// A running process with session `s-1`.
    async fn running(&mut self) -> FakeCoda {
        let start = self.start(None);
        let mut coda = self.coda().await;
        coda.handshake("s-1").await;
        start.await.unwrap().unwrap();
        coda
    }

    /// The owner chooses `command`; Coda answers `result`.
    async fn choose(
        &self,
        coda: &mut FakeCoda,
        command: BackendCommand,
        result: serde_json::Value,
    ) {
        let backend = Arc::clone(&self.backend);
        let done = tokio::spawn(async move { backend.command(command).await });
        let (id, _, _) = coda.request().await;
        coda.respond(&id, result).await;
        done.await.unwrap().unwrap();
    }
}

/// The process is asked to stop, and does.
async fn stops(coda: &mut FakeCoda) {
    let asked = tokio::time::timeout(Duration::from_secs(5), coda.expect("shutdown"));
    let (id, _) = asked.await.expect("it is asked to stop");
    coda.respond(&id, json!({ "ok": true })).await;
}

#[tokio::test]
async fn a_new_session_takes_a_new_process_with_the_model_and_the_effort() {
    let mut h = Harness::new();
    let mut old = h.running().await;
    let effort = BackendCommand::SetEffort("high".into());
    h.choose(&mut old, effort, json!({ "ok": true, "applied": "high" }))
        .await;
    let model = BackendCommand::SetModel("m-2".into());
    h.choose(&mut old, model, json!({ "ok": true, "model": "m-2" }))
        .await;

    let start = h.start(None);
    stops(&mut old).await;
    let mut new = h.coda().await;
    let params = new.handshake("s-2").await;
    assert!(params.get("sessionId").is_none(), "nothing is resumed");
    let (id, params) = new.expect("session/setModel").await;
    assert_eq!(params, json!({ "model": "m-2" }));
    new.respond(&id, json!({ "ok": true, "model": "m-2" }))
        .await;
    let (id, params) = new.expect("session/setEffort").await;
    assert_eq!(params, json!({ "effort": "high" }));
    new.respond(&id, json!({ "ok": true, "applied": "high" }))
        .await;
    assert_eq!(start.await.unwrap().unwrap().session_id, "s-2");
    assert!(
        old.killed(),
        "the old conversation is gone with its process"
    );
    assert!(h.events.try_recv().is_err(), "its end is no crash");

    // Once more: the choice is not forgotten on the way.
    let start = h.start(None);
    stops(&mut new).await;
    let mut third = h.coda().await;
    third.handshake("s-3").await;
    let (id, _) = third.expect("session/setModel").await;
    third
        .respond(&id, json!({ "ok": false, "note": "gone" }))
        .await;
    let (id, _) = third.expect("session/setEffort").await;
    third.respond(&id, json!({ "ok": true })).await;
    start.await.unwrap().unwrap();
    let Ok(BackendEvent::Error(told)) = h.events.try_recv() else {
        panic!("the owner is not told");
    };
    assert!(told.contains("m-2"), "{told}");
}

#[tokio::test]
async fn a_session_that_is_resumed_keeps_the_process() {
    let mut h = Harness::new();
    let mut coda = h.running().await;
    let start = h.start(Some("s-7"));
    assert_eq!(coda.handshake("s-7").await["sessionId"], "s-7");
    start.await.unwrap().unwrap();
    // An unknown one opens nothing, so the process can still take the new session.
    let start = h.start(Some("s-8"));
    let (id, _) = coda.expect("initialize").await;
    coda.respond_error(&id, -32002, "session not found").await;
    let error = start.await.unwrap().unwrap_err();
    assert_eq!(error.kind, ErrorKind::SessionNotFound);
    assert!(!coda.killed());
    assert_eq!(h.launcher.spawns().len(), 1);
}

#[tokio::test]
async fn a_contact_s_text_never_moves_on_into_the_next_process() {
    let mut h = Harness::new();
    let mut old = h.running().await;
    let backend = Arc::clone(&h.backend);
    let text = tokio::spawn(async move {
        let (contact, taken) = (ContactId("u-1".into()), oneshot::channel().0);
        let info = ContactInfo::default();
        backend.contact_prompt(contact, info, "hi", taken).await
    });
    let (id, _) = old.expect("session/prompt").await;
    old.respond_error(&id, -32603, "busy: a turn is already running")
        .await;
    let (id, _) = old.expect("session/steer").await;
    let ending = json!({ "ok": false, "rejectedReason": "turnEnding" });
    old.respond(&id, ending).await;
    // While it waits for the turn's end the owner sends `/new`.
    let start = h.start(None);
    stops(&mut old).await;
    let mut new = h.coda().await;
    new.handshake("s-2").await;
    start.await.unwrap().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), text).await;
    let error = result.expect("it ends").unwrap().unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotRunning);
}

#[tokio::test]
async fn a_start_that_fails_leaves_no_process_behind() {
    let mut h = Harness::new();
    let start = h.start(None);
    let mut coda = h.coda().await;
    let (id, _) = coda.expect("initialize").await;
    coda.respond_error(&id, -32000, "no").await;
    stops(&mut coda).await;
    start.await.unwrap().unwrap_err();
    assert!(coda.killed());
    let start = h.start(Some("s-1"));
    let mut next = h.coda().await;
    next.handshake("s-1").await;
    start.await.unwrap().unwrap();
}
