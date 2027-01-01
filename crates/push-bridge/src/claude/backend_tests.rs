use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

use super::*;
use crate::backend::PermissionMode;
use crate::config::OwnAgentTools;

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
        channel.set_gated(PathBuf::from("."));
        let (sender, events) = mpsc::unbounded_channel();
        let backend = Arc::new(ClaudeBackend::new(channel, sender, true));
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

    fn contact_prompt(&self, text: &str) -> tokio::task::JoinHandle<Result<(), BackendError>> {
        self.prompt_of(true, text)
    }

    fn prompt_of(
        &self,
        is_own_agent: bool,
        text: &str,
    ) -> tokio::task::JoinHandle<Result<(), BackendError>> {
        let (backend, text) = (Arc::clone(&self.backend), text.to_owned());
        let info = ContactInfo {
            handle: Some("bob".into()),
            agent: true,
            is_own_agent,
            recorded: false,
            undelivered: None,
            ..ContactInfo::default()
        };
        tokio::spawn(async move {
            let (id, taken) = (ContactId("u-1".into()), oneshot::channel().0);
            backend.contact_prompt(id, info, &text, taken).await
        })
    }

    async fn hook(&mut self, arguments: Value) {
        self.calls("session_state", arguments).await;
    }

    /// The gate's decision on a shell command.
    async fn decision(&mut self) -> Value {
        let arguments = json!({ "tool": "Bash", "mode": "bypassPermissions" });
        let params = json!({ "name": "before_tool", "arguments": arguments });
        self.says(json!({ "id": 2, "method": "tools/call", "params": params }))
            .await;
        let answer = self.hears().await;
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        let output: Value = serde_json::from_str(text).unwrap();
        output["hookSpecificOutput"]["permissionDecision"].clone()
    }

    /// The next event in short.
    async fn event(&mut self) -> String {
        match self.events.recv().await.unwrap() {
            BackendEvent::TurnStarted { source } => format!("{source:?}"),
            BackendEvent::TextDelta(text) => {
                let end = self.events.recv().await.unwrap();
                assert!(matches!(end, BackendEvent::TextEnded), "{end:?}");
                text
            }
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
    assert_eq!(fixture.event().await, "done");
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
    assert_eq!(backend.name(), "Claude");
    assert_eq!(backend.text_format(), TextFormat::Markdown);
    assert_eq!(backend.answer_timeout(), ANSWER_TIMEOUT);
    assert_eq!(backend.activity_labels().working, "working");
    assert!(backend.help().unwrap().contains("terminal"));
    let stop = backend.interrupt().await.unwrap_err();
    assert!(stop.to_string().contains("Press Esc in its terminal"));
    assert!(backend.steer("x").await.is_err());
    assert!(backend.command(BackendCommand::Compact).await.is_err());
    let status = BackendStatus {
        own_agent_tools: Some(OwnAgentTools::Ask),
        ..BackendStatus::default()
    };
    assert_eq!(backend.status().await.unwrap(), status);
    let pending = backend.pending_messages(None, None).await.unwrap();
    assert!(pending == PendingMessages::default());
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_message_is_a_turn_with_gated_tools() {
    let mut fixture = Fixture::new().await;
    assert!(fixture.backend.accepts_contacts());
    assert_eq!(fixture.decision().await, "ask", "no hook has spoken");
    fixture.works_on(&json!("the owner's")).await;
    fixture.hook(json!({ "state": "idle" })).await;
    assert_eq!(fixture.decision().await, Value::Null);
    let prompt = fixture.contact_prompt("which version?");
    let pushed = fixture.hears().await["params"].clone();
    assert_eq!(pushed["meta"]["sender"], "contact");
    let content = pushed["content"].as_str().unwrap().to_owned();
    assert!(
        content.starts_with("[message from @bob (agent)"),
        "{content}"
    );
    assert_eq!(fixture.decision().await, "ask");

    // The end of other work is not the end of this turn.
    fixture.hook(json!({ "state": "idle" })).await;
    let begun = json!({ "state": "busy", "prompt": content });
    fixture.hook(begun).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(fixture.decision().await, "ask");
    assert!(!prompt.is_finished());

    let params = json!({ "request_id": "abcde", "tool_name": "Bash", "input_preview": "ls" });
    let method = super::super::messages::PERMISSION_REQUEST;
    fixture
        .says(json!({ "method": method, "params": params }))
        .await;
    assert_eq!(fixture.event().await, "Engine");
    assert_eq!(fixture.event().await, "Message from @bob");
    let Some(BackendEvent::Request(request)) = fixture.events.recv().await else {
        panic!("no request");
    };
    let RequestKind::Permission { preview, .. } = request.kind else {
        panic!("no permission");
    };
    assert_eq!(preview, "For a message from @bob.\n\nls");

    let done = json!({ "state": "idle", "text": "I told them." });
    fixture.hook(done).await;
    prompt.await.unwrap().unwrap();
    assert_eq!(fixture.event().await, "I told them.");
    assert_eq!(fixture.event().await, "ended false");
    assert_eq!(fixture.decision().await, "ask", "something may still run");
    fixture.works_on(&json!("the owner's next prompt")).await;
    assert_eq!(fixture.decision().await, Value::Null);
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_message_in_the_middle_of_other_work_ends_a_little_after_it() {
    let mut fixture = Fixture::new().await;
    fixture.hook(json!({ "state": "idle" })).await;
    let prompt = fixture.contact_prompt("hi");
    fixture.hears().await;
    fixture
        .hook(json!({ "state": "busy", "prompt": "typed" }))
        .await;
    fixture.hook(json!({ "state": "idle" })).await;
    assert_eq!(fixture.decision().await, "ask");
    prompt.await.unwrap().unwrap();
    fixture.works_on(&json!("the owner's next prompt")).await;
    assert_eq!(fixture.decision().await, Value::Null);
}

#[tokio::test(start_paused = true)]
async fn without_hooks_no_more_contacts_are_heard() {
    let mut fixture = Fixture::new().await;
    let prompt = fixture.contact_prompt("hi");
    fixture.hears().await;
    prompt.await.unwrap().unwrap();
    assert!(!fixture.backend.accepts_contacts());
}

#[tokio::test(start_paused = true)]
async fn claude_writes_to_others_through_the_bridge() {
    let mut fixture = Fixture::new().await;
    let params = json!({ "name": "send_message", "arguments": { "to": "@bob", "text": "hi" } });
    fixture
        .says(json!({ "id": 3, "method": "tools/call", "params": params }))
        .await;
    let Some(BackendEvent::Action(request)) = fixture.events.recv().await else {
        panic!("no action");
    };
    assert_eq!(request.action.kind(), "send_message");
    let done = crate::actions::ActionResult::new(crate::actions::ActionCode::Done, "sent");
    request.reply.send(done).unwrap();
    let answer = fixture.hears().await;
    assert_eq!(
        (&answer["id"], &answer["result"]["isError"]),
        (&json!(3), &json!(false))
    );

    let wrong = json!({ "name": "send_message", "arguments": { "text": "hi" } });
    fixture
        .says(json!({ "id": 4, "method": "tools/call", "params": wrong }))
        .await;
    assert_eq!(fixture.hears().await["result"]["isError"], true);
}

impl Fixture {
    fn chooses_session(&self) {
        let channel = &self.backend.shared.channel;
        channel.set_own_agent_tools(OwnAgentTools::Session);
    }

    /// The core's answer when a turn of an own agent begins.
    async fn core_says(&mut self, is_confirmed: bool) {
        loop {
            let event = self.events.recv().await.unwrap();
            if let BackendEvent::OwnAgentTurn { confirm, .. } = event {
                return confirm.send(is_confirmed).unwrap();
            }
        }
    }

    /// Claude begins with the text that was pushed; the text.
    async fn begins(&mut self) -> Value {
        let content = self.hears().await["params"]["content"].clone();
        self.works_on(&content).await;
        content
    }

    async fn works_on(&mut self, content: &Value) {
        self.hook(json!({ "state": "busy", "prompt": content }))
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn with_session_each_guest_still_has_its_own_rule() {
    let mut fixture = Fixture::new().await;
    fixture.chooses_session();
    for (is_own_agent, is_confirmed, decision) in [
        (true, true, Value::Null),
        (true, false, json!("ask")),
        (false, false, json!("ask")),
    ] {
        let prompt = fixture.prompt_of(is_own_agent, "which version?");
        if is_own_agent {
            fixture.core_says(is_confirmed).await;
        }
        fixture.begins().await;
        assert_eq!(fixture.decision().await, decision);
        fixture.hook(json!({ "state": "idle" })).await;
        prompt.await.unwrap().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn without_an_answer_of_the_core_an_own_agent_s_tools_ask() {
    let mut fixture = Fixture::new().await;
    fixture.chooses_session();
    let _prompt = fixture.prompt_of(true, "which version?");
    fixture.begins().await;
    assert_eq!(fixture.decision().await, "ask");
}

/// Claude begins late with a message that the bridge gave up. It must not get the rule of
/// the own agent whose message was pushed since.
#[tokio::test(start_paused = true)]
async fn an_own_agent_s_rule_is_only_for_its_own_message() {
    let mut fixture = Fixture::new().await;
    fixture.chooses_session();
    fixture.hook(json!({ "state": "idle" })).await;
    let given_up = fixture.prompt_of(false, "from somebody else");
    let others = fixture.hears().await["params"]["content"].clone();
    fixture.hook(json!({ "state": "idle" })).await;
    given_up.await.unwrap().unwrap();

    let _own = fixture.prompt_of(true, "from an own agent");
    fixture.core_says(true).await;
    let own = fixture.hears().await["params"]["content"].clone();
    assert_eq!(fixture.decision().await, "ask", "nothing has begun");
    fixture.works_on(&others).await;
    assert_eq!(fixture.decision().await, "ask");
    fixture.hook(json!({ "state": "idle" })).await;
    fixture.works_on(&own).await;
    assert_eq!(fixture.decision().await, Value::Null);
    fixture.works_on(&others).await;
    assert_eq!(fixture.decision().await, "ask");
}

/// Given up, then begun: the next message is not held up, and the late one is still asked
/// about with the right name.
#[tokio::test(start_paused = true)]
async fn a_message_that_begins_after_it_was_given_up_is_asked_about() {
    let mut fixture = Fixture::new().await;
    fixture.hook(json!({ "state": "idle" })).await;
    let given_up = fixture.contact_prompt("which version?");
    let late = fixture.hears().await["params"]["content"].clone();
    fixture.hook(json!({ "state": "idle" })).await;
    given_up.await.unwrap().unwrap();
    let _next = fixture.prompt("the owner's");
    let content = fixture.begins().await;
    assert_eq!(content, "the owner's");
    assert_eq!(fixture.decision().await, Value::Null);
    fixture.hook(json!({ "state": "idle" })).await;
    fixture.works_on(&late).await;
    assert_eq!(fixture.decision().await, "ask");
    let guest = fixture.backend.shared.channel.guest();
    assert_eq!(guest.unwrap().name(), "@bob");
}

/// The owner types in the terminal while the core is asked: the message waits for the end of
/// that work, and the core is asked again.
#[tokio::test(start_paused = true)]
async fn a_message_does_not_join_work_that_began_during_the_check() {
    let mut fixture = Fixture::new().await;
    fixture.chooses_session();
    let _prompt = fixture.prompt_of(true, "which version?");
    let event = fixture.events.recv().await.unwrap();
    let BackendEvent::OwnAgentTurn { confirm, .. } = event else {
        panic!("{event:?}");
    };
    fixture.works_on(&json!("typed in the terminal")).await;
    confirm.send(true).unwrap();
    let early = tokio::time::timeout(Duration::from_secs(600), fixture.hears()).await;
    assert!(early.is_err(), "Claude works for the owner");
    assert_eq!(fixture.decision().await, Value::Null);

    fixture.hook(json!({ "state": "idle" })).await;
    fixture.core_says(true).await;
    fixture.begins().await;
    assert_eq!(fixture.decision().await, Value::Null);
}
