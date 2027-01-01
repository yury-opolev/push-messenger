//! The bridge end to end: the core with a test backend or the Coda backend over a scripted
//! `coda serve`, and a test messenger.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use push_bridge::backend::{
    Answer, Backend, BackendEvent, ErrorKind, PermissionMode, RequestKind, SteerOutcome, TurnSource,
};
use push_bridge::coda::CodaBackend;
use push_bridge::coda::testing::{FakeCoda, FakeLauncher};
use push_bridge::control::ControlHub;
use push_bridge::core::{Bridge, BridgeError, BridgeOptions, PRIVATE};
use push_bridge::folders;
use push_bridge::messenger::{Call, TestMessenger, param, template};
use push_bridge::state::StateFile;
use push_bridge::test_backend::{TestBackend, error};
use push_bridge::voice::VoiceSetup;
use push_bridge::voice::adapter::router::AdapterSetup;
use push_bridge::voice::adapter::supervisor::{Started, Starter, Supervisor};
use push_bridge::voice::phone::FakePhone;
use push_bridge_control::transport::{Listener, connect};
use push_bridge_control::{BridgeState, Event as ControlEvent, ServerLine, Status, endpoint_for};
use push_sdk::{ActivityState, CallEvent, CallId, ClientMsgId, Event, UserId};
use push_voice_adapter_proto::BridgeHello;
use push_voice_adapter_testkit::{Fixture, InProcess, Log, Script, duplex, fixture};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// A scratch folder with `root/work`, `root/other` and `outside`, removed on drop. Its
/// name is short so that masking leaves its paths alone.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("pbt-{}", &id[..10]));
        for folder in ["root/work", "root/other", "outside"] {
            std::fs::create_dir_all(path.join(folder)).unwrap();
        }
        Self(path)
    }

    fn real(&self, folder: &str) -> PathBuf {
        folders::resolve(folder, &self.0, std::slice::from_ref(&self.0)).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Harness {
    messenger: Arc<TestMessenger>,
    state: Arc<StateFile>,
    root: PathBuf,
    work: PathBuf,
    outside: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    run: Option<JoinHandle<Result<(), BridgeError>>>,
    _scratch: Scratch,
}

impl Harness {
    /// Runs the bridge over `backend`, which reports through `events`.
    fn run(backend: Arc<dyn Backend>, events: mpsc::UnboundedReceiver<BackendEvent>) -> Self {
        Self::run_with(backend, events, None)
    }

    /// [`Harness::run`], reporting to `hub` and taking its actions.
    fn run_with(
        backend: Arc<dyn Backend>,
        events: mpsc::UnboundedReceiver<BackendEvent>,
        hub: Option<&ControlHub>,
    ) -> Self {
        Self::run_full(backend, events, hub, None)
    }

    /// [`Harness::run_with`], taking the owner's calls with `voice`.
    fn run_full(
        backend: Arc<dyn Backend>,
        events: mpsc::UnboundedReceiver<BackendEvent>,
        hub: Option<&ControlHub>,
        voice: Option<VoiceSetup>,
    ) -> Self {
        let scratch = Scratch::new();
        let (root, work, outside) = (
            scratch.real("root"),
            scratch.real("root/work"),
            scratch.real("outside"),
        );
        let state = Arc::new(StateFile::load(&scratch.0.join("state.json")).unwrap());
        let (messenger, messenger_events) = TestMessenger::new();
        let mut bridge = Bridge::new(
            Arc::clone(&messenger),
            backend,
            events,
            messenger_events,
            Arc::clone(&state),
            BridgeOptions {
                roots: vec![root.clone()],
                default_folder: work.clone(),
                default_mode: PermissionMode::Default,
                ..Default::default()
            },
        );
        if let Some(hub) = hub {
            bridge = bridge.with_control(hub.handle(), hub.calls());
        }
        if let Some(voice) = voice {
            bridge = bridge.with_voice(voice);
        }
        let (stop, stopped) = oneshot::channel::<()>();
        let run = tokio::spawn(bridge.run(async {
            let _ = stopped.await;
        }));
        Self {
            messenger,
            state,
            root,
            work,
            outside,
            stop: Some(stop),
            run: Some(run),
            _scratch: scratch,
        }
    }

    /// With a [`TestBackend`], once it started.
    async fn with_test_backend() -> (Self, Arc<TestBackend>) {
        let (backend, events) = TestBackend::channel();
        let harness = Self::run(Arc::clone(&backend) as Arc<dyn Backend>, events);
        backend.wait_for("start", 1).await;
        settle().await;
        (harness, backend)
    }

    async fn stop(&mut self) -> Result<(), BridgeError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.run.take().expect("running").await.unwrap()
    }

    fn replies(&self) -> Vec<String> {
        self.messenger.reply_texts()
    }

    /// The cards sent: `(id, template)`.
    fn cards(&self) -> Vec<(ClientMsgId, String)> {
        self.messenger
            .sent_rich()
            .into_iter()
            .map(|(id, body)| (id, template(&body)))
            .filter(|(_, tpl)| !tpl.starts_with("agent.reply@"))
            .collect()
    }

    /// The `count`th card, once sent.
    async fn card(&self, count: usize) -> (ClientMsgId, String) {
        self.messenger
            .wait_until("a card", |_| self.cards().len() >= count)
            .await;
        self.cards().swap_remove(count - 1)
    }

    /// The latest reply containing `text`, once sent.
    async fn reply_containing(&self, text: &str) -> String {
        self.messenger
            .wait_until(text, |_| {
                self.replies().iter().any(|reply| reply.contains(text))
            })
            .await;
        self.replies()
            .into_iter()
            .rfind(|reply| reply.contains(text))
            .unwrap()
    }

    async fn activity(&self, state: ActivityState) {
        self.messenger
            .wait_until("an activity", |_| {
                self.messenger
                    .activities()
                    .last()
                    .is_some_and(|(last, _)| *last == state)
            })
            .await;
    }

    /// The activity states sent, repeats folded.
    fn activity_states(&self) -> Vec<ActivityState> {
        let mut states: Vec<ActivityState> = Vec::new();
        for (state, _) in self.messenger.activities() {
            if states.last() != Some(&state) {
                states.push(state);
            }
        }
        states
    }

    /// The text of the last edit.
    fn last_edit(&self) -> String {
        let (_, body) = self.messenger.edits().pop().expect("an edit");
        param(&body, "text").unwrap()
    }
}

/// Lets the bridge handle everything waiting (paused time moves on only when every
/// task is idle).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

fn permission() -> RequestKind {
    RequestKind::Permission {
        tool: "Bash".into(),
        preview: "cargo test".into(),
    }
}

fn start_call(folder: &Path, session: &str, mode: &str) -> String {
    format!(
        "start folder={} session={session} mode={mode}",
        folder.display()
    )
}

fn count(calls: &[String], prefix: &str) -> usize {
    calls.iter().filter(|call| call.starts_with(prefix)).count()
}

/// 1. A prompt gives a reply that is edited; a permission request gives an approval card
/// the owner answers; the turn ends idle. An engine-started turn and an agent message
/// are shown.
#[tokio::test(start_paused = true)]
async fn a_turn_with_an_approval_end_to_end() {
    let (h, backend) = Harness::with_test_backend().await;
    h.messenger.owner_says("fix the bug");
    backend.wait_for("prompt fix the bug", 1).await;

    backend.turn_started(TurnSource::Prompt);
    backend.emit(BackendEvent::ThinkingDelta("hmm".into()));
    backend.text("Looking");
    h.messenger
        .wait_until("the reply", |_| h.messenger.sent_rich().len() == 1)
        .await;
    backend.emit(BackendEvent::ToolStarted {
        id: "c1".into(),
        tool: "read_file".into(),
        target: "src/main.rs".into(),
        task: None,
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!h.messenger.edits().is_empty(), "edited after 2 s");

    let answer = backend.request(permission());
    let (card, tpl) = h.card(1).await;
    assert_eq!(tpl, "agent.approval@1");
    h.activity(ActivityState::Waiting).await;
    h.messenger.answer(card, &["approve"]);
    assert_eq!(answer.await, Ok(Answer::Permission(true)));
    h.activity(ActivityState::Working).await;

    backend.emit(BackendEvent::ToolFinished {
        id: "c1".into(),
        failed: false,
    });
    backend.text("Fixed.");
    backend.turn_ended(false);
    h.activity(ActivityState::Idle).await;
    assert_eq!(
        h.last_edit(),
        "Looking",
        "the reply before the card ends there"
    );
    assert_eq!(
        h.replies().last().map(String::as_str),
        Some("Fixed."),
        "what follows the answer is a new reply"
    );
    assert_eq!(
        h.activity_states(),
        [
            ActivityState::Working,
            ActivityState::Waiting,
            ActivityState::Working,
            ActivityState::Idle
        ]
    );
    assert!(
        h.messenger
            .activities()
            .contains(&(ActivityState::Working, Some("read_file src/main.rs".into())))
    );

    backend.turn_started(TurnSource::Engine);
    backend.text("The background build passed.");
    backend.turn_ended(false);
    h.messenger
        .wait_until("the engine's reply", |_| h.messenger.sent_rich().len() == 4)
        .await;
    h.activity(ActivityState::Idle).await;
    assert_eq!(h.last_edit(), "The background build passed.");

    backend.emit(BackendEvent::AgentMessage {
        cursor: 7,
        label: "Deploy".into(),
        text: "Deployed to staging.".into(),
        urgent: false,
    });
    h.reply_containing("Deployed to staging.").await;
    let (_, body) = h.messenger.sent_rich().pop().unwrap();
    assert_eq!(param(&body, "title").as_deref(), Some("Deploy"));
    assert_eq!(h.state.get().agent_message_cursor, Some(7));
    assert_eq!(count(&backend.calls(), "prompt"), 1);
}

/// 2. The same flow against the Coda backend and a scripted `coda serve`.
#[tokio::test]
async fn a_turn_with_an_approval_through_coda() {
    let (launcher, mut fakes) = FakeLauncher::new();
    let (sender, events) = mpsc::unbounded_channel();
    let backend = Arc::new(CodaBackend::with_launcher(launcher.clone(), sender));
    let mut h = Harness::run(backend, events);
    let mut fake: FakeCoda = within(fakes.recv()).await.unwrap();
    within(fake.handshake("s-1")).await;
    assert_eq!(
        launcher.spawns(),
        [(h.work.clone(), PermissionMode::Default)]
    );

    h.messenger.owner_says("fix the bug");
    let (prompt, params) = within(fake.expect("session/prompt")).await;
    assert_eq!(params, json!({"text": "fix the bug"}));
    fake.notify(
        "event/activity",
        json!({"turnId": "t1", "phase": "preparing", "phaseSince": "x"}),
    )
    .await;
    fake.notify("event/assistantText", json!({"delta": "Looking"}))
        .await;
    within(
        h.messenger
            .wait_until("the reply", |_| h.messenger.sent_rich().len() == 1),
    )
    .await;

    let request = fake
        .send_request(
            "request/permission",
            json!({"toolName": "run_command", "inputPreview": "cargo test", "requestId": "r1"}),
        )
        .await;
    let (card, tpl) = within(h.card(1)).await;
    assert_eq!(tpl, "agent.approval@1");
    within(h.activity(ActivityState::Waiting)).await;
    h.messenger.answer(card, &["approve"]);
    let response = within(fake.response(&request)).await;
    assert_eq!(response["result"], json!({"allow": true}));

    fake.notify(
        "event/turnEnded",
        json!({"turnId": "t1", "interrupted": false}),
    )
    .await;
    fake.respond(&prompt, json!({"ok": true, "interrupted": false}))
        .await;
    within(h.activity(ActivityState::Idle)).await;
    assert_eq!(h.last_edit(), "Looking");
    assert_eq!(h.state.get().sessions.values().collect::<Vec<_>>(), ["s-1"]);
    h.run.take().unwrap().abort();
}

/// 3. A stranger hears "This agent is private." at most once an hour; nothing reaches
/// the backend.
#[tokio::test(start_paused = true)]
async fn a_stranger_is_told_once_an_hour() {
    let (h, backend) = Harness::with_test_backend().await;
    let stranger = UserId::new();
    let conversation = h.messenger.conversation_with(stranger);
    h.messenger.says(stranger, "run rm -rf /");
    h.messenger
        .wait_until("the reply", |_| h.messenger.texts().len() == 1)
        .await;
    h.messenger.says(stranger, "please");
    h.messenger.owner_says("ping");
    backend.wait_for("prompt ping", 1).await;
    assert_eq!(h.messenger.texts(), [(conversation, PRIVATE.to_owned())]);
    tokio::time::sleep(Duration::from_secs(61 * 60)).await;
    h.messenger.says(stranger, "again");
    h.messenger
        .wait_until("the second reply", |_| h.messenger.texts().len() == 2)
        .await;
    let calls = backend.calls();
    assert_eq!(count(&calls, "prompt") + count(&calls, "steer"), 1);
}

/// 4. Unanswered cards time out after 10 minutes: a permission gets `{allow:false}`, a
/// question is declined with -32800, and the owner reads "No answer; skipped".
#[tokio::test(start_paused = true)]
async fn unanswered_cards_time_out() {
    let (launcher, mut fakes) = FakeLauncher::new();
    let (sender, events) = mpsc::unbounded_channel();
    let backend = Arc::new(CodaBackend::with_launcher(launcher, sender));
    let mut h = Harness::run(backend, events);
    let mut fake = fakes.recv().await.unwrap();
    fake.handshake("s-1").await;

    let permission = fake
        .send_request(
            "request/permission",
            json!({"toolName": "write_file", "inputPreview": "a.txt"}),
        )
        .await;
    h.card(1).await;
    let shown = tokio::time::Instant::now();
    let response = fake.response(&permission).await;
    assert_eq!(response["result"], json!({"allow": false}));
    assert!(shown.elapsed() >= Duration::from_secs(599));
    h.reply_containing("No answer; skipped").await;

    let question = fake
        .send_request(
            "request/question",
            json!({"question": "Which?", "options": ["A", "B"], "multiSelect": false, "allowFreeText": true}),
        )
        .await;
    h.card(2).await;
    let response = fake.response(&question).await;
    assert_eq!(response["error"]["code"], -32800);
    h.messenger
        .wait_until("two skips", |_| {
            h.replies()
                .iter()
                .filter(|reply| reply.as_str() == "No answer; skipped")
                .count()
                == 2
        })
        .await;
    h.activity(ActivityState::Idle).await;
    h.run.take().unwrap().abort();
}

/// 5. Text during a turn steers it; a busy prompt steers too; a steer refused because the
/// turn is ending is sent as a prompt once the turn ended.
#[tokio::test(start_paused = true)]
async fn busy_text_steers_or_waits_for_the_turn_to_end() {
    let (h, backend) = Harness::with_test_backend().await;
    backend.turn_started(TurnSource::Prompt);
    h.messenger.owner_says("also check the tests");
    backend.wait_for("steer also check the tests", 1).await;

    backend.turn_ended(false);
    settle().await;
    backend.next_prompt(Err(error("session/prompt", ErrorKind::Busy)));
    backend.next_steer(Ok(SteerOutcome::TurnEnding));
    h.messenger.owner_says("and the docs");
    backend.wait_for("steer and the docs", 1).await;
    backend.turn_started(TurnSource::Engine);
    settle().await;
    assert_eq!(
        count(&backend.calls(), "prompt and the docs"),
        1,
        "waits for the turn"
    );
    backend.turn_ended(false);
    backend.wait_for("prompt and the docs", 2).await;
    assert_eq!(
        backend.calls()[1..],
        [
            "steer also check the tests",
            "prompt and the docs",
            "steer and the docs",
            "prompt and the docs"
        ]
    );
}

/// 6. The backend exits: the reply says so, open cards are declined, and it restarts with
/// backoff (1, 2, 4 s) resuming the stored session, then says what was lost.
#[tokio::test(start_paused = true)]
async fn an_exited_backend_restarts_with_backoff() {
    let (h, backend) = Harness::with_test_backend().await;
    backend.turn_started(TurnSource::Prompt);
    backend.text("Working on it");
    let answer = backend.request(permission());
    h.card(1).await;
    backend.fail_next_start(ErrorKind::NotRunning);
    backend.fail_next_start(ErrorKind::NotRunning);
    let exited_at = tokio::time::Instant::now();
    backend.emit(BackendEvent::Exited {
        reason: "exit code 1".into(),
    });
    h.reply_containing("Declined: Test stopped.").await;
    // The card says it too, so nobody can answer it any more.
    assert_eq!(h.last_edit(), "Declined: Test stopped.");
    let edits = h.messenger.edits();
    let is_reply = |(_, body): &(_, String)| body.contains("Working on it");
    assert!(edits.iter().any(is_reply), "the reply stays as it was");
    h.reply_containing("(Test stopped; restarting)").await;
    drop(answer);

    h.reply_containing(
        "Test restarted. Undelivered background messages and in-memory schedules were lost.",
    )
    .await;
    let starts: Vec<_> = backend
        .timed_calls()
        .into_iter()
        .filter(|(_, call)| call.starts_with("start"))
        .collect();
    assert_eq!(starts.len(), 4);
    let offsets: Vec<u128> = starts[1..]
        .iter()
        .map(|(at, _)| (*at - exited_at).as_millis())
        .collect();
    for (offset, expected) in offsets.iter().zip([1_000, 3_000, 7_000]) {
        assert!((expected..expected + 100).contains(offset), "{offsets:?}");
    }
    for (_, call) in &starts[1..] {
        assert_eq!(*call, start_call(&h.work, "session-1", "default"));
    }
    h.activity(ActivityState::Idle).await;
}

/// 7. `/cd` outside the roots is refused with the roots listed; `/mode bypass` needs its
/// card, shows in `/status`, and `/new` resets it.
#[tokio::test(start_paused = true)]
async fn folder_and_approval_commands() {
    let (mut h, backend) = Harness::with_test_backend().await;
    h.messenger
        .owner_says(&format!("/cd {}", h.outside.display()));
    let refused = h.reply_containing("Cannot switch to").await;
    assert!(refused.contains("outside the allowed roots"), "{refused}");
    assert!(
        refused.contains(&format!("Allowed roots: {}", h.root.display())),
        "{refused}"
    );
    h.messenger.owner_says("/cd ../../outside");
    h.messenger
        .wait_until("a second refusal", |_| {
            h.replies()
                .iter()
                .filter(|reply| reply.contains("Cannot switch to"))
                .count()
                == 2
        })
        .await;
    assert_eq!(count(&backend.calls(), "start"), 1);

    h.messenger.owner_says("/mode bypass");
    let (card, _) = h.card(1).await;
    let body = h.messenger.sent_rich().pop().unwrap().1;
    assert_eq!(
        param(&body, "title").as_deref(),
        Some("Turn off approvals?")
    );
    h.messenger.answer(card, &["reject"]);
    h.reply_containing("Approvals stay on.").await;
    assert_eq!(count(&backend.calls(), "command"), 0);

    h.messenger.owner_says("/mode bypass");
    let (card, _) = h.card(2).await;
    h.messenger.answer(card, &["approve"]);
    h.reply_containing("Approvals are off until /new.").await;
    assert!(
        backend
            .calls()
            .contains(&"command SetPermissionMode(bypassPermissions)".to_owned())
    );
    h.messenger.owner_says("/status");
    let status = h.reply_containing("Permission mode:").await;
    assert!(
        status.contains("Permission mode: bypassPermissions (approvals are OFF until /new)"),
        "{status}"
    );

    h.messenger.owner_says("/new");
    h.reply_containing("New session session-2").await;
    assert!(
        backend
            .calls()
            .contains(&start_call(&h.work, "None", "default"))
    );
    h.messenger.owner_says("/status");
    h.reply_containing("Permission mode: default").await;
    assert_eq!(
        h.state.get().sessions.values().last().map(String::as_str),
        Some("session-2")
    );
    assert!(
        h.messenger
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::SendText { .. }))
    );
    assert_eq!(h.stop().await, Ok(()));
}

/// 8. A whole run with secrets in every input writes none of them to the log.
#[tokio::test(start_paused = true)]
async fn the_log_holds_no_input_text() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&buffer);
    let subscriber = push_bridge::logging::subscriber(
        move || LogSink(Arc::clone(&sink)),
        tracing_subscriber::EnvFilter::new("trace"),
    );
    // Global: a thread-local default misses events whose callsites other tests' threads
    // registered first. The other tests' events land here too, and must be clean as well.
    tracing::subscriber::set_global_default(subscriber).unwrap();
    const JWT: &str = "eyJhbGciOiJFUzI1NiJ9.eyJzdWIiOiJTRUNSRVQifQ.c2lnbmF0dXJlU0VDUkVU";

    let (mut h, backend) = Harness::with_test_backend().await;
    h.messenger.says(UserId::new(), "SECRET-STRANGER");
    h.messenger
        .owner_says(&format!("SECRET-PROMPT password=hunter2 {JWT}"));
    backend.wait_for("prompt SECRET-PROMPT", 1).await;
    backend.turn_started(TurnSource::Prompt);
    backend.emit(BackendEvent::ThinkingDelta("SECRET-THINKING".into()));
    backend.text("SECRET-TEXT");
    backend.emit(BackendEvent::ToolStarted {
        id: "SECRET-ID".into(),
        tool: "SECRET-TOOL".into(),
        target: "SECRET-TARGET".into(),
        task: Some("SECRET-SUBTASK".into()),
    });
    backend.emit(BackendEvent::TaskStarted {
        id: "SECRET-TASK-ID".into(),
        description: "SECRET-TASK".into(),
        background: true,
    });
    h.messenger.owner_says("SECRET-STEER");
    backend.wait_for("steer SECRET-STEER", 1).await;

    let approval = backend.request(RequestKind::Permission {
        tool: "SECRET-TOOL".into(),
        preview: "SECRET-PREVIEW".into(),
    });
    let (card, _) = h.card(1).await;
    h.messenger.answer(card, &["approve"]);
    assert_eq!(approval.await, Ok(Answer::Permission(true)));
    let question = backend.request(RequestKind::Question {
        question: "SECRET-QUESTION".into(),
        options: vec!["SECRET-OPTION".into()],
        multi_select: false,
        allow_free_text: true,
    });
    h.card(2).await;
    h.messenger.owner_says("SECRET-ANSWER");
    assert_eq!(question.await, Ok(Answer::Question("SECRET-ANSWER".into())));
    let plan = backend.request(RequestKind::Plan {
        plan: "SECRET-PLAN".into(),
    });
    let (card, _) = h.card(3).await;
    h.messenger.answer(card, &["reject"]);
    assert_eq!(plan.await, Ok(Answer::Plan(false)));

    backend.emit(BackendEvent::TaskCompleted {
        id: "SECRET-TASK-ID".into(),
        description: "SECRET-TASK".into(),
        status: push_bridge::backend::TaskStatus::Completed,
        background: true,
        report: Some("SECRET-REPORT".into()),
    });
    backend.emit(BackendEvent::Error("SECRET-ERROR".into()));
    backend.emit(BackendEvent::ToolFinished {
        id: "SECRET-ID".into(),
        failed: true,
    });
    backend.turn_ended(true);
    h.activity(ActivityState::Idle).await;
    backend.emit(BackendEvent::AgentMessage {
        cursor: 1,
        label: "SECRET-LABEL".into(),
        text: "SECRET-AGENT-MESSAGE".into(),
        urgent: false,
    });
    h.reply_containing("SECRET-AGENT-MESSAGE").await;

    backend.next_command(Err(error("session/setGoal", ErrorKind::Other)));
    h.messenger.owner_says("/goal SECRET-GOAL");
    h.reply_containing("session/setGoal").await;
    h.messenger.owner_says("/btw SECRET-ASIDE");
    backend.wait_for("command AskAside", 1).await;
    h.messenger.owner_says("/cd SECRET-FOLDER");
    h.reply_containing("Cannot switch to").await;
    backend.emit(BackendEvent::Exited {
        reason: "SECRET-EXIT".into(),
    });
    h.reply_containing("restarted").await;
    assert_eq!(h.stop().await, Ok(()));

    let log = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    for event in ["turn_started", "turn_ended", "card_answered", "command"] {
        assert!(log.contains(event), "{event} is logged: {log}");
    }
    for secret in ["SECRET", "hunter2", "eyJ"] {
        assert!(!log.contains(secret), "{secret} is in the log: {log}");
    }
}

struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The control channel end to end, through a real per-user endpoint: `hello`, `status`
/// over the transport, and `shutdown` ending the run with `Ok`.
#[tokio::test]
async fn the_control_channel_serves_status_and_shutdown() {
    let id = format!(
        "test-{}-{}",
        std::process::id(),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let hub = ControlHub::new(id.clone(), true);
    let (backend, events) = TestBackend::channel();
    let mut h = Harness::run_with(Arc::clone(&backend) as Arc<dyn Backend>, events, Some(&hub));
    within(backend.wait_for("start", 1)).await;
    // Unix: the socket lives under a runtime dir of our own inside the scratch folder.
    let endpoint = endpoint_for(&id, Some(h._scratch.0.as_os_str())).expect("an endpoint");
    let serving = hub.serve(Listener::bind(&endpoint).unwrap());
    let (reader, mut writer) = tokio::io::split(within(connect(&endpoint)).await.unwrap());
    let mut lines = BufReader::new(reader).lines();
    let mut next = async || -> ServerLine {
        let line = within(lines.next_line()).await.unwrap().expect("a line");
        serde_json::from_str(&line).unwrap()
    };
    let ServerLine::Event(hello) = next().await else {
        panic!("hello first");
    };
    assert!(
        matches!(&hello.event, ControlEvent::Hello { instance, .. } if *instance == id),
        "{hello:?}"
    );

    let mut request = 0;
    let status = loop {
        request += 1;
        let line = format!("{{\"id\":{request},\"method\":\"status\"}}\n");
        writer.write_all(line.as_bytes()).await.unwrap();
        let response = loop {
            if let ServerLine::Response(response) = next().await {
                break response;
            }
        };
        assert_eq!(response.id, request);
        let status: Status = serde_json::from_value(response.result.unwrap()).unwrap();
        if status.state == Some(BridgeState::Idle) {
            break status;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(status.instance, id);
    assert_eq!(status.folder, Some(h.work.display().to_string()));
    assert_eq!(status.session.as_deref(), Some("session-1"));

    writer
        .write_all(b"{\"id\":100,\"method\":\"shutdown\"}\n")
        .await
        .unwrap();
    let response = loop {
        if let ServerLine::Response(response) = next().await {
            break response;
        }
    };
    assert_eq!(
        (response.id, response.result),
        (100, Some(json!({"stopping": true})))
    );
    assert_eq!(within(h.run.take().unwrap()).await.unwrap(), Ok(()));
    assert_eq!(backend.calls().last().map(String::as_str), Some("stop"));
    serving.abort();
}

/// A control client over an in-process stream that keeps every line it receives.
struct PeekClient {
    lines: Arc<Mutex<Vec<String>>>,
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    reading: JoinHandle<()>,
}

impl PeekClient {
    fn connect(hub: &ControlHub) -> Self {
        let (client, server) = tokio::io::duplex(1 << 20);
        hub.serve_stream(server);
        let (reader, writer) = tokio::io::split(client);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let reading = tokio::spawn(async move {
            let mut reader = BufReader::new(reader).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                kept.lock().unwrap().push(line);
            }
        });
        Self {
            lines,
            writer,
            reading,
        }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Sends request `id` and returns its response line.
    async fn request(&mut self, id: u64, method: &str) -> String {
        let line = format!("{{\"id\":{id},\"method\":\"{method}\"}}\n");
        self.writer.write_all(line.as_bytes()).await.unwrap();
        let wanted = format!("{{\"id\":{id},");
        within(async {
            loop {
                if let Some(line) = self.lines().into_iter().find(|l| l.starts_with(&wanted)) {
                    return line;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }
}

/// Everything on the control channel is content-free except the `peek` response: the
/// owner's text, the agent's reply and step and a card's question never show anywhere
/// else, and `peek` returns them.
#[tokio::test(start_paused = true)]
async fn only_the_peek_carries_the_conversation_over_the_control_channel() {
    const MARKER: &str = "zq-marker-7731";
    let hub = ControlHub::new("0011223344556677".into(), true);
    let (backend, events) = TestBackend::channel();
    let mut h = Harness::run_with(Arc::clone(&backend) as Arc<dyn Backend>, events, Some(&hub));
    let mut client = PeekClient::connect(&hub);
    within(backend.wait_for("start", 1)).await;
    settle().await;

    h.messenger.owner_says(&format!("look for {MARKER}"));
    within(backend.wait_for("prompt", 1)).await;
    backend.turn_started(TurnSource::Prompt);
    backend.emit(BackendEvent::ToolStarted {
        id: "1".into(),
        tool: "Bash".into(),
        target: format!("grep -r {MARKER}"),
        task: None,
    });
    backend.emit(BackendEvent::ToolFinished {
        id: "1".into(),
        failed: false,
    });
    backend.text(&format!("Found {MARKER} twice."));
    backend.turn_ended(false);
    within(h.activity(ActivityState::Idle)).await;
    let answer = backend.request(RequestKind::Question {
        question: format!("Remove {MARKER}?"),
        options: vec!["Yes".into(), "No".into()],
        multi_select: false,
        allow_free_text: false,
    });
    let (card, _) = h.card(1).await;
    h.messenger.answer(card, &["o1"]);
    assert_eq!(within(answer).await, Ok(Answer::Question("Yes".into())));
    settle().await;

    let status = client.request(8, "status").await;
    let lines = client.lines();
    for method in ["hello", "state_changed", "turn_started", "turn_ended"] {
        assert!(
            lines.iter().any(|l| l.contains(&format!("\"{method}\""))),
            "{method}: {lines:#?}"
        );
    }
    for event in ["request_opened", "request_closed", "peek_changed"] {
        assert!(
            lines.iter().any(|l| l.contains(event)),
            "{event}: {lines:#?}"
        );
    }
    assert!(status.contains("\"ok\":true"), "{status}");
    for line in &lines {
        assert!(!line.contains(MARKER), "{line}");
    }

    let peek = client.request(9, "peek").await;
    let response: serde_json::Value = serde_json::from_str(&peek).unwrap();
    let texts: Vec<&str> = response["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["text"].as_str().unwrap())
        .collect();
    for wanted in [
        format!("look for {MARKER}"),
        format!("✓ Bash grep -r {MARKER}"),
        format!("Found {MARKER} twice."),
        format!("Remove {MARKER}? [Yes] [No]"),
        "Yes".to_owned(),
    ] {
        assert!(texts.contains(&wanted.as_str()), "{wanted}: {texts:#?}");
    }
    client.reading.abort();
    h.stop().await.unwrap();
}

/// With `"peek": false`, nothing is recorded: `peek` answers `peek_disabled` and no
/// `peek_changed` goes out.
#[tokio::test(start_paused = true)]
async fn a_bridge_without_the_peek_answers_peek_disabled() {
    let hub = ControlHub::new("0011223344556677".into(), false);
    let (backend, events) = TestBackend::channel();
    let mut h = Harness::run_with(Arc::clone(&backend) as Arc<dyn Backend>, events, Some(&hub));
    let mut client = PeekClient::connect(&hub);
    within(backend.wait_for("start", 1)).await;
    h.messenger.owner_says("hello");
    within(backend.wait_for("prompt hello", 1)).await;
    backend.turn_started(TurnSource::Prompt);
    backend.text("Hi.");
    backend.turn_ended(false);
    within(h.activity(ActivityState::Idle)).await;
    let peek = client.request(3, "peek").await;
    assert!(peek.contains("\"peek_disabled\""), "{peek}");
    assert!(
        !client.lines().iter().any(|l| l.contains("peek_changed")),
        "{:#?}",
        client.lines()
    );
    client.reading.abort();
    h.stop().await.unwrap();
}

/// Starts the testkit's scripted adapter in-process, `script` each time.
struct TestkitStarter {
    script: Script,
    logs: std::sync::Mutex<Vec<Log>>,
}

#[async_trait::async_trait]
impl Starter for TestkitStarter {
    async fn start(&self) -> std::io::Result<Started> {
        let InProcess {
            reader,
            writer,
            log,
            task: _,
        } = duplex(self.script.clone());
        self.logs.lock().unwrap().push(log);
        Ok(Started {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: None,
        })
    }
}

impl TestkitStarter {
    /// What its adapters started to speak.
    fn spoken(&self) -> Vec<String> {
        self.logs
            .lock()
            .unwrap()
            .iter()
            .flat_map(Log::spoken)
            .collect()
    }
}

/// A call through the public API: the owner's call is answered and greeted, an utterance
/// is posted and prompted, the reply is spoken, "approve" answers a card by voice, and a
/// stranger's call is declined.
#[tokio::test(start_paused = true)]
async fn a_voice_call_end_to_end() {
    let prompt = Fixture::named("prompt");
    let approve = Fixture::named("approve");
    let starter = Arc::new(TestkitStarter {
        script: Script::with_words(fixture::all_words()),
        logs: std::sync::Mutex::default(),
    });
    let supervisor = Supervisor::with_starter(
        Arc::clone(&starter) as Arc<dyn Starter>,
        BridgeHello::v1("1.2.3", "en-US"),
    );
    let mut ready = supervisor.current();
    within(ready.wait_for(Option::is_some)).await.unwrap();
    let phone = FakePhone::new();
    let (sender, events) = mpsc::unbounded_channel();
    let backend = Arc::new(TestBackend::new("Coda", sender));
    let h = Harness::run_full(
        Arc::clone(&backend) as Arc<dyn Backend>,
        events,
        None,
        Some(VoiceSetup {
            phone: phone.clone(),
            policy: Default::default(),
            adapter: AdapterSetup::new(supervisor, "en-US"),
        }),
    );
    backend.wait_for("start", 1).await;
    settle().await;
    let spoken = |text: &str| starter.spoken().iter().any(|said| said == text);
    let until_spoken = |text: &'static str| {
        let spoken = &spoken;
        async move {
            within(async {
                while !spoken(text) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        }
    };
    let ring = |caller: UserId| {
        let call_id = CallId::new();
        h.messenger.inject(Event::Call(CallEvent::Incoming {
            call_id,
            caller_id: caller,
            offer_sdp: "offer".into(),
            expires_at_ms: i64::MAX,
        }));
        call_id
    };

    ring(h.messenger.owner_id());
    let call = within(phone.wait_answered()).await;
    until_spoken("Connected to Coda in work.").await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    call.say_paced(&prompt.audio()).await;
    within(backend.wait_for("prompt run the tests", 1)).await;
    let transcript = h
        .messenger
        .sent_rich()
        .into_iter()
        .find(|(_, body)| template(body) == "agent.transcript@1")
        .map(|(_, body)| param(&body, "text"))
        .expect("a transcript");
    assert_eq!(transcript.as_deref(), Some("run the tests"));

    backend.turn_started(TurnSource::Prompt);
    backend.text("All tests pass.\n");
    let answer = backend.request(permission());
    let (card, tpl) = h.card(2).await;
    assert_eq!(tpl, "agent.approval@1");
    until_spoken("All tests pass.").await;
    until_spoken("Coda wants to use Bash. Approve or reject?").await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    call.say_paced(&approve.audio()).await;
    assert_eq!(within(answer).await, Ok(Answer::Permission(true)));
    until_spoken("Approved.").await;
    let (_, edit) = h
        .messenger
        .edits()
        .into_iter()
        .rfind(|(id, _)| *id == card)
        .expect("the card was closed");
    assert_eq!(template(&edit), "agent.reply@1");
    assert_eq!(
        param(&edit, "text").as_deref(),
        Some("🎤 Answered by voice: Approve.")
    );
    backend.turn_ended(false);

    let stranger = ring(UserId::new());
    within(phone.wait_declined(1)).await;
    assert_eq!(phone.declined(), [(stranger, false)]);
    assert_eq!(phone.answered(), [call.call_id]);
}
