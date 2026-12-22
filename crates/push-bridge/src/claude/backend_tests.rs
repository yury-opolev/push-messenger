use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

use super::*;
use crate::backend::PermissionMode;

/// The backend with a session that says what a test tells it to.
struct Fixture {
    backend: Arc<ClaudeBackend>,
    events: mpsc::UnboundedReceiver<BackendEvent>,
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
}

impl Fixture {
    async fn new() -> Self {
        let (input, server_input) = tokio::io::duplex(1 << 16);
        let (server_output, output) = tokio::io::duplex(1 << 16);
        let channel = Channel::serve(server_input, server_output);
        let (sender, events) = mpsc::unbounded_channel();
        let backend = Arc::new(ClaudeBackend::new(channel, sender));
        backend.start(options()).await.unwrap();
        let mut fixture = Self {
            backend,
            events,
            input,
            output: BufReader::new(output).lines(),
        };
        fixture
            .says(json!({ "method": "notifications/initialized" }))
            .await;
        fixture
    }

    async fn says(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    /// Calls a tool and takes its answer.
    async fn calls(&mut self, tool: &str, arguments: Value) {
        let params = json!({ "name": tool, "arguments": arguments });
        self.says(json!({ "id": 1, "method": "tools/call", "params": params }))
            .await;
        assert_eq!(self.hears().await["id"], 1);
    }

    async fn hears(&mut self) -> Value {
        let line = self.output.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn prompt(&self, text: &str) -> tokio::task::JoinHandle<Result<(), BackendError>> {
        let (backend, text) = (Arc::clone(&self.backend), text.to_owned());
        tokio::spawn(async move { backend.prompt(&text).await })
    }

    /// The next event in short.
    async fn event(&mut self) -> String {
        match self.events.recv().await.unwrap() {
            BackendEvent::TurnStarted { source } => format!("{source:?}"),
            BackendEvent::TextDelta(text) => text,
            BackendEvent::TurnEnded { interrupted } => format!("ended {interrupted}"),
            other => panic!("{other:?}"),
        }
    }
}

fn options() -> StartOptions {
    StartOptions {
        folder: PathBuf::from("."),
        session: None,
        permission_mode: PermissionMode::Default,
        restore: false,
        recorded: true,
    }
}

#[tokio::test(start_paused = true)]
async fn a_turn_runs_from_the_owner_s_text_to_the_final_reply() {
    let mut fixture = Fixture::new().await;
    let prompt = fixture.prompt("build it");
    let pushed = fixture.hears().await;
    assert_eq!(pushed["params"]["content"], "build it");
    assert_eq!(pushed["params"]["meta"]["recorded"], "true");
    assert_eq!(fixture.event().await, "Prompt");
    let more = json!({ "text": "building", "more": true });
    fixture.calls("reply", more).await;
    assert_eq!(fixture.event().await, "building");
    assert!(!prompt.is_finished());
    fixture.calls("reply", json!({ "text": "done" })).await;
    assert_eq!(fixture.event().await, "\n\ndone");
    assert_eq!(fixture.event().await, "ended false");
    prompt.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_next_text_waits_until_claude_is_idle() {
    let mut fixture = Fixture::new().await;
    let first = fixture.prompt("one");
    fixture.hears().await;
    let busy = json!({ "state": "busy" });
    fixture.calls("session_state", busy).await;
    let second = fixture.prompt("two");
    fixture.calls("reply", json!({ "text": "1" })).await;
    first.await.unwrap().unwrap();
    let early = tokio::time::timeout(Duration::from_secs(600), fixture.hears()).await;
    assert!(early.is_err(), "Claude has not finished");

    let idle = json!({ "state": "idle" });
    fixture.calls("session_state", idle).await;
    assert_eq!(fixture.hears().await["params"]["content"], "two");
    fixture.calls("reply", json!({ "text": "2" })).await;
    second.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn claude_s_last_text_is_the_reply_when_it_sent_none() {
    let mut fixture = Fixture::new().await;
    let idle = json!({ "state": "idle", "text": "Hello!" });
    let prompt = fixture.prompt("hello");
    fixture.hears().await;
    fixture.calls("session_state", idle.clone()).await;
    prompt.await.unwrap().unwrap();

    // After a final reply, and for work the owner began in the terminal, it stays there.
    let prompt = fixture.prompt("again");
    fixture.hears().await;
    fixture.calls("reply", json!({ "text": "Hi" })).await;
    fixture.calls("session_state", idle.clone()).await;
    fixture.calls("session_state", idle).await;
    prompt.await.unwrap().unwrap();
    for expected in [
        "Prompt",
        "Hello!",
        "ended false",
        "Prompt",
        "Hi",
        "ended false",
    ] {
        assert_eq!(fixture.event().await, expected);
    }
    assert!(fixture.events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_turn_without_a_reply_says_so() {
    let mut fixture = Fixture::new().await;
    let prompt = fixture.prompt("one");
    fixture.hears().await;
    let idle = json!({ "state": "idle" });
    fixture.calls("session_state", idle.clone()).await;
    assert_eq!(fixture.event().await, "Prompt");
    assert_eq!(fixture.event().await, NO_REPLY);
    assert_eq!(fixture.event().await, "ended false");
    prompt.await.unwrap().unwrap();

    // With news only, the turn just ends; without a turn nothing happens.
    let prompt = fixture.prompt("two");
    fixture.hears().await;
    let more = json!({ "text": "news", "more": true });
    fixture.calls("reply", more).await;
    fixture.calls("session_state", idle.clone()).await;
    fixture.calls("session_state", idle).await;
    prompt.await.unwrap().unwrap();
    for expected in ["Prompt", "news", "ended false"] {
        assert_eq!(fixture.event().await, expected);
    }
    assert!(fixture.events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_reply_on_its_own_is_its_own_turn() {
    let mut fixture = Fixture::new().await;
    let news = json!({ "text": "news", "more": true });
    fixture.calls("reply", news).await;
    for expected in ["Engine", "news", "ended false"] {
        assert_eq!(fixture.event().await, expected);
    }
}

#[tokio::test]
async fn only_a_yes_of_the_owner_allows_a_tool() {
    let mut fixture = Fixture::new().await;
    for (answer, behavior) in [
        (Some(Answer::Permission(true)), "allow"),
        (Some(Answer::Permission(false)), "deny"),
        (Some(Answer::Decline), "deny"),
        (None, "deny"),
    ] {
        let params = json!({ "request_id": "abcde", "tool_name": "Bash", "description": "List" });
        fixture
            .says(json!({ "method": super::super::messages::PERMISSION_REQUEST, "params": params }))
            .await;
        let Some(BackendEvent::Request(request)) = fixture.events.recv().await else {
            panic!("no request");
        };
        let kind = RequestKind::Permission {
            tool: "Bash".into(),
            preview: "List".into(),
        };
        assert!(request.kind == kind);
        match answer {
            Some(answer) => request.responder.answer(answer),
            None => drop(request.responder),
        }
        let sent = fixture.hears().await["params"].clone();
        assert_eq!(sent, json!({ "request_id": "abcde", "behavior": behavior }));
    }
}

#[tokio::test]
async fn a_question_is_withdrawn_once_claude_goes_on() {
    let mut fixture = Fixture::new().await;
    let params = json!({ "request_id": "abcde", "tool_name": "Bash" });
    let method = super::super::messages::PERMISSION_REQUEST;
    fixture
        .says(json!({ "method": method, "params": params }))
        .await;
    let Some(BackendEvent::Request(request)) = fixture.events.recv().await else {
        panic!("no request");
    };
    assert!(!request.responder.is_withdrawn());
    fixture.calls("reply", json!({ "text": "done" })).await;
    assert_eq!(fixture.event().await, "Engine");
    tokio::task::yield_now().await;
    assert!(request.responder.is_withdrawn());
    assert!(fixture.backend.asks_elsewhere());
}

#[tokio::test(start_paused = true)]
async fn stopping_the_backend_ends_what_waits() {
    let mut fixture = Fixture::new().await;
    let running = fixture.prompt("one");
    fixture.hears().await;
    let waiting = fixture.prompt("two");
    tokio::time::sleep(Duration::from_secs(5)).await;
    fixture.backend.stop().await;
    running.await.unwrap().unwrap();
    let error = waiting.await.unwrap().unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotRunning);
}

#[tokio::test]
async fn it_says_what_it_cannot_do() {
    let fixture = Fixture::new().await;
    let backend = &fixture.backend;
    assert!(backend.capabilities().is_empty());
    assert!(!backend.accepts_contacts());
    assert_eq!(backend.name(), "Claude");
    assert_eq!(backend.text_format(), TextFormat::Markdown);
    assert_eq!(backend.answer_timeout(), ANSWER_TIMEOUT);
    assert_eq!(backend.activity_labels().working, "working");
    assert!(backend.help().unwrap().contains("terminal"));
    let stop = backend.interrupt().await.unwrap_err();
    assert!(stop.to_string().contains("Press Esc in its terminal"));
    assert!(backend.steer("x").await.is_err());
    assert!(backend.command(BackendCommand::Compact).await.is_err());
    assert_eq!(backend.status().await.unwrap(), BackendStatus::default());
    let pending = backend.pending_messages(None, None).await.unwrap();
    assert!(pending == PendingMessages::default());
}
