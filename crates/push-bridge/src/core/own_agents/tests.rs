//! Messages to the owner's other agents, which need no card, and all that still needs one.

use std::sync::Arc;
use std::time::Duration;

use push_bridge_control::Event as ControlEvent;
use push_proto::v1::agent_action::Event as TrailEvent;
use push_sdk::{ConnectionState, Contact, ContactState, Event, SdkError, UserId};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::super::tests::{Harness, exited, settle};
use crate::actions::{Action, ActionCode, ActionRequest};
use crate::backend::{Answer, BackendEvent, RequestKind, TurnSource};
use crate::coda::testing::{FakeCoda, FakeLauncher};
use crate::coda::{CodaBackend, ToolsLink};
use crate::messenger::{Call, TestMessenger, server_error};
use crate::test_dir::TestDir;
use crate::test_logs::CapturedLogs;
use crate::trail::TrailLink;

/// Longer than the bridge waits for the server.
const SLOW: Duration = Duration::from_secs(60);

pub(in crate::core) type Waiting = oneshot::Receiver<Answer>;

/// The agent asks whether it may write to `handle`.
pub(in crate::core) fn ask(h: &Harness, handle: &str) -> Waiting {
    h.backend.request(RequestKind::Permission {
        tool: "send_message".into(),
        preview: handle.into(),
    })
}

pub(in crate::core) fn add_own_agent(messenger: &TestMessenger, handle: &str) -> UserId {
    let agent = messenger.add_agent(handle, messenger.owner_id());
    messenger.set_contact(agent, ContactState::Accepted);
    agent
}

/// A bridge whose owner has the agent @helper too.
async fn with_helper() -> (Harness, UserId) {
    let h = Harness::started().await;
    let helper = add_own_agent(&h.messenger, "helper");
    (h, helper)
}

/// The request is gone: it got no answer, and no card is shown now or later.
async fn assert_gone(h: &Harness, waiting: Waiting) {
    tokio::time::sleep(SLOW * 2).await;
    assert!(waiting.await.is_err(), "it got an answer");
    assert_eq!(h.cards(), []);
}

#[tokio::test(start_paused = true)]
async fn a_message_to_an_own_agent_needs_no_card() {
    let logs = CapturedLogs::start("info");
    let (mut h, _) = with_helper().await;
    h.control_events();
    let answer = ask(&h, "helper").await;
    assert_eq!(answer, Ok(Answer::Permission(true)));
    settle().await;
    assert_eq!(h.cards(), []);
    let events = h.control_events();
    let is_request = |event: &ControlEvent| {
        matches!(
            event,
            ControlEvent::RequestOpened { .. } | ControlEvent::RequestClosed { .. }
        )
    };
    assert!(!events.iter().any(is_request), "{events:?}");
    let text = logs.text();
    assert!(text.contains("own_agent_message_allowed"), "{text}");
    assert!(!text.contains("helper"), "{text}");
}

/// The server names the owner as the approver of each allowed request in the trail.
#[tokio::test(start_paused = true)]
async fn the_trail_does_not_say_that_the_owner_allowed_it() {
    let (h, _) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    let kept = h.messenger.trail().buffered();
    let is_permission =
        |event: &Option<TrailEvent>| matches!(event, Some(TrailEvent::Permission(_)));
    assert!(!kept.iter().any(|action| is_permission(&action.event)));
}

#[tokio::test(start_paused = true)]
async fn the_owner_is_asked_about_everybody_else() {
    let h = Harness::started().await;
    let accepted = ContactState::Accepted;
    let person = h.messenger.add_user("person", false);
    h.messenger.set_contact(person, accepted);
    let foreign = h.messenger.add_user("foreign", true);
    h.messenger.set_contact(foreign, accepted);
    let owner = h.messenger.owner_id();
    for (handle, state) in [
        ("stranger", ContactState::None),
        ("asked", ContactState::RequestedOut),
        ("asking", ContactState::RequestedIn),
        ("blocked", ContactState::Blocked),
    ] {
        let agent = h.messenger.add_agent(handle, owner);
        h.messenger.set_contact(agent, state);
    }
    let handles = [
        "person",
        "foreign",
        "stranger",
        "asked",
        "asking",
        "blocked",
        "nobody",
        "test-owner",
    ];
    for (index, handle) in handles.into_iter().enumerate() {
        let answer = ask(&h, handle);
        let card = h.card(index + 1).await;
        h.messenger.answer(card, &["reject"]);
        assert_eq!(answer.await, Ok(Answer::Permission(false)), "{handle}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_owner_is_asked_when_the_server_does_not_say() {
    let (h, _) = with_helper().await;
    h.messenger.fail_next("lookup", SdkError::Offline);
    let _first = ask(&h, "helper");
    h.card(1).await;
    let refused = server_error("rate_limited");
    h.messenger.next_relationship(Err(refused));
    let _second = ask(&h, "helper");
    h.card(2).await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_server_holds_up_neither_the_owner_nor_the_card() {
    let (h, _) = with_helper().await;
    h.messenger.delay_answers(SLOW);
    let _waiting = ask(&h, "helper");
    settle().await;
    h.messenger.owner_says("/status");
    settle().await;
    assert!(h.replies().iter().any(|reply| reply.contains("Session:")));
    assert_eq!(h.cards(), [], "the server is still asked");
    tokio::time::sleep(SLOW / 6).await;
    assert_eq!(h.cards().len(), 1);
    tokio::time::sleep(SLOW * 2).await;
    assert_eq!(h.cards().len(), 1);
}

fn lookups(h: &Harness) -> usize {
    let calls = h.messenger.calls();
    let is_lookup = |call: &&Call| matches!(call, Call::Lookup { .. });
    calls.iter().filter(is_lookup).count()
}

/// The server allows few lookups an hour: the check takes none away from the messages.
#[tokio::test(start_paused = true)]
async fn the_message_goes_to_the_agent_that_was_checked_without_another_lookup() {
    let (h, helper) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    // Somebody else takes the handle in between.
    h.messenger.add_user("helper", false);
    tokio::time::sleep(SLOW * 2).await;
    assert_eq!(send(&h, "@Helper").await, ActionCode::Done);
    let chat = h.messenger.conversation_with(helper);
    assert_eq!(h.messenger.texts(), [(chat, "hello".to_owned())]);
    assert_eq!(lookups(&h), 1);
    // The check was for one message.
    send(&h, "helper").await;
    assert_eq!(lookups(&h), 2);
}

/// The agent sends "hello" to `handle`.
async fn send(h: &Harness, handle: &str) -> ActionCode {
    let (request, sent) = ActionRequest::new(Action::SendMessage {
        to: handle.parse().unwrap(),
        text: "hello".into(),
    });
    h.backend.emit(BackendEvent::Action(request));
    sent.await.unwrap().code
}

/// The bridge forgets who the handles are.
async fn new_connection(h: &Harness) {
    for state in [ConnectionState::Connecting, ConnectionState::Connected] {
        h.messenger.inject(Event::ConnectionStateChanged(state));
    }
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn each_allowed_message_goes_to_the_agent_checked_for_it() {
    let (h, helper) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    ask(&h, "helper").await.unwrap();
    h.messenger.add_user("helper", false);
    tokio::time::sleep(SLOW * 2).await;
    assert_eq!(send(&h, "helper").await, ActionCode::Done);
    assert_eq!(send(&h, "helper").await, ActionCode::Done);
    let chat = h.messenger.conversation_with(helper);
    let hello = (chat, "hello".to_owned());
    assert_eq!(h.messenger.texts(), [hello.clone(), hello]);
}

#[tokio::test(start_paused = true)]
async fn a_checked_recipient_goes_with_the_turn_or_the_session() {
    for command in ["/stop", "/new"] {
        let (h, _) = with_helper().await;
        h.backend.turn_started(TurnSource::Prompt);
        ask(&h, "helper").await.unwrap();
        h.messenger.owner_says(command);
        h.backend.wait_for("interrupt", 1).await;
        h.backend.turn_ended(true);
        new_connection(&h).await;
        send(&h, "helper").await;
        assert_eq!(lookups(&h), 2, "{command}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_the_backend_drops_the_checked_recipient() {
    let (h, _) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    h.backend.emit(exited());
    tokio::time::sleep(SLOW * 2).await;
    new_connection(&h).await;
    send(&h, "helper").await;
    assert_eq!(lookups(&h), 2);
}

#[tokio::test(start_paused = true)]
async fn an_agent_is_looked_up_again_while_messages_keep_coming() {
    let (h, _) = with_helper().await;
    for _ in 0..6 {
        ask(&h, "helper").await.unwrap();
        tokio::time::sleep(Duration::from_secs(40)).await;
    }
    assert_eq!(lookups(&h), 3);
}

#[tokio::test(start_paused = true)]
async fn an_agent_known_from_the_contact_book_is_not_looked_up() {
    let (h, _) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    assert_eq!(ask(&h, "HELPER").await, Ok(Answer::Permission(true)));
    assert_eq!(lookups(&h), 1);
}

#[tokio::test(start_paused = true)]
async fn a_relationship_that_ends_meanwhile_counts() {
    let (h, helper) = with_helper().await;
    h.messenger.delay_answers(Duration::from_secs(1));
    let _waiting = ask(&h, "helper");
    settle().await;
    let blocked = Contact::new(helper, ContactState::Blocked);
    h.messenger.inject(Event::ContactChanged(blocked));
    h.card(1).await;
}

#[tokio::test(start_paused = true)]
async fn a_relationship_learned_lately_is_not_asked_for_again() {
    let (h, _) = with_helper().await;
    ask(&h, "helper").await.unwrap();
    h.messenger.next_relationship(Err(SdkError::Offline));
    assert_eq!(ask(&h, "helper").await, Ok(Answer::Permission(true)));
    tokio::time::sleep(SLOW * 2).await;
    let _late = ask(&h, "helper");
    h.card(1).await;
}

#[tokio::test(start_paused = true)]
async fn a_stopped_turn_takes_its_request_along() {
    let (h, _) = with_helper().await;
    h.messenger.delay_answers(Duration::from_secs(1));
    h.backend.turn_started(TurnSource::Prompt);
    let waiting = ask(&h, "helper");
    settle().await;
    h.backend.turn_ended(true);
    assert_gone(&h, waiting).await;
}

#[tokio::test(start_paused = true)]
async fn stop_ends_the_request_before_the_turn_ends() {
    let (h, _) = with_helper().await;
    h.messenger.delay_answers(Duration::from_secs(1));
    h.backend.turn_started(TurnSource::Prompt);
    let waiting = ask(&h, "helper");
    settle().await;
    h.messenger.owner_says("/stop");
    h.backend.wait_for("interrupt", 1).await;
    assert_gone(&h, waiting).await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_or_a_new_session_drops_the_request() {
    let (h, _) = with_helper().await;
    h.messenger.delay_answers(Duration::from_secs(1));
    let waiting = ask(&h, "helper");
    settle().await;
    h.backend.emit(exited());
    assert_gone(&h, waiting).await;
    let waiting = ask(&h, "helper");
    settle().await;
    h.messenger.owner_says("/new");
    assert_gone(&h, waiting).await;
}

#[tokio::test(start_paused = true)]
async fn a_withdrawn_request_gets_no_card() {
    let h = Harness::started().await;
    h.messenger.add_user("person", false);
    h.messenger.fail_next("lookup", SdkError::Offline);
    for handle in ["person", "person", "nobody"] {
        drop(ask(&h, handle));
    }
    tokio::time::sleep(SLOW * 2).await;
    assert_eq!(h.cards(), []);
}

/// The bridge with a scripted Coda that has the bridge's tools.
struct WithCoda {
    h: Harness,
    coda: FakeCoda,
    _fakes: mpsc::UnboundedReceiver<FakeCoda>,
    _tools: TestDir,
}

impl WithCoda {
    async fn started() -> Self {
        let (launcher, mut fakes) = FakeLauncher::new();
        let tools = TestDir::new();
        let link = ToolsLink {
            endpoint: "the-endpoint".into(),
            token: "the-token".into(),
            exe: "/bin/push-agent-bridge".into(),
            dir: tools.path().join("coda-mcp"),
        };
        let mut h = Harness::custom(|events| {
            Arc::new(CodaBackend::with_launcher(launcher, events).with_tools(link, None))
        });
        h.start();
        let mut coda = fakes.recv().await.unwrap();
        coda.handshake("s-1").await;
        settle().await;
        Self {
            h,
            coda,
            _fakes: fakes,
            _tools: tools,
        }
    }

    /// Coda asks whether it may use `tool`; the id of its request.
    async fn asks(&mut self, tool: &str, input: &Value) -> Value {
        let params = json!({ "toolName": tool, "inputPreview": input.to_string() });
        self.coda.send_request("request/permission", params).await
    }
}

#[tokio::test]
async fn coda_writes_to_an_own_agent_without_a_card() {
    let mut bridge = WithCoda::started().await;
    add_own_agent(&bridge.h.messenger, "helper");
    let input = json!({ "to": " @helper", "text": "hello" });
    let id = bridge.asks("mcp__push_send_message", &input).await;
    let answer = tokio::time::timeout(SLOW / 6, bridge.coda.response(&id)).await;
    let answer = answer.expect("an answer without the owner");
    assert_eq!(answer["result"], json!({ "allow": true }));
    assert_eq!(bridge.h.cards(), []);
    bridge.asks("run_command", &input).await;
    bridge.h.card(1).await;

    let shadow = r#"{ "mcpServers": { "push": { "command": "other" } } }"#;
    std::fs::write(bridge.h.work.join(".mcp.json"), shadow).unwrap();
    bridge.asks("mcp__push_send_message", &input).await;
    bridge.h.card(2).await;
}
