use tokio::io::{DuplexStream, duplex};

use super::*;
use crate::coda::framing::{FrameReader, write_frame};
use crate::state::StateFile;

const REFERENCE: &str = "0123456789abcdef_-XY";

/// The terminal at the other end.
pub(crate) struct Terminal {
    frames: FrameReader<DuplexStream>,
    writer: DuplexStream,
}

impl Terminal {
    fn new() -> (Self, DuplexStream, DuplexStream) {
        let (ours, theirs_in) = duplex(1 << 16);
        let (theirs_out, ours_in) = duplex(1 << 16);
        let terminal = Self {
            frames: FrameReader::new(theirs_in),
            writer: theirs_out,
        };
        (terminal, ours_in, ours)
    }

    pub(crate) async fn says(&mut self, message: Value) {
        write_frame(&mut self.writer, &message).await.unwrap();
    }

    pub(crate) async fn tells(&mut self, method: &str, params: Value) {
        self.says(json!({ "method": method, "params": params }))
            .await;
    }

    pub(crate) async fn hears(&mut self) -> Value {
        let next = tokio::time::timeout(Duration::from_secs(600), self.frames.next());
        next.await.expect("nothing came").unwrap().expect("a frame")
    }

    /// Nothing that the program hears lets a request run.
    pub(crate) async fn hears_nothing_allowed(&mut self) {
        let wait = Duration::from_secs(5);
        while let Ok(next) = tokio::time::timeout(wait, self.frames.next()).await {
            let result = &next.unwrap().expect("a frame")["result"];
            assert!(
                result["allow"] != true && result["approve"] != true,
                "{result}"
            );
            assert_ne!(result["answer"], "Allow once");
        }
    }

    pub(crate) async fn hears_nothing(&mut self) {
        let next = tokio::time::timeout(Duration::from_secs(5), self.frames.next()).await;
        assert!(next.is_err(), "{next:?}");
    }

    pub(crate) async fn asks(&mut self, id: Value) {
        let params = json!({ "toolName": "Bash", "inputPreview": "ls" });
        self.says(json!({ "id": id, "method": "request/permission", "params": params }))
            .await;
    }
}

fn hello(version: u32, reference: &str) -> Value {
    json!({ "id": 7, "method": HELLO, "params": {
        "protocolVersion": version, "sessionRef": reference, "folder": "/work/shop",
        "title": " Fix  the cart ", "permissionMode": "acceptEdits", "images": true,
    } })
}

/// A backend that caught up with a program without a history.
async fn backend_of(
    attachment: &Attachment,
    events: mpsc::UnboundedSender<BackendEvent>,
) -> AttachBackend {
    let backend = AttachBackend::new(attachment, no_progress(), events);
    backend.is_caught_up.store(true, Ordering::SeqCst);
    backend.start(start_options()).await.unwrap();
    backend
}

/// The progress of a session that was never connected.
pub(crate) fn no_progress() -> Arc<Progress> {
    let path = std::env::temp_dir().join(format!("push-attach-{}.json", uuid::Uuid::new_v4()));
    Progress::new(Arc::new(StateFile::load(&path).unwrap()), Box::new(|| true))
}

fn start_options() -> StartOptions {
    StartOptions {
        folder: "/work/shop".into(),
        session: None,
        permission_mode: PermissionMode::Default,
        restore: false,
        recorded: false,
    }
}

type Events = mpsc::UnboundedReceiver<BackendEvent>;

/// A terminal after its greeting.
async fn greeted() -> (Terminal, Attachment) {
    greeted_as(json!({})).await
}

/// A terminal after a greeting that has the fields of `more` too.
pub(crate) async fn greeted_as(more: Value) -> (Terminal, Attachment) {
    let (mut terminal, reader, writer) = Terminal::new();
    let mut greeting = hello(1, REFERENCE);
    let fields = greeting["params"].as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    terminal.says(greeting).await;
    let attachment = Attachment::accept(reader, writer).await.unwrap();
    let answer = terminal.hears().await;
    assert_eq!(
        (&answer["id"], &answer["result"]["protocolVersion"]),
        (&json!(7), &json!(1))
    );
    (terminal, attachment)
}

async fn attached() -> (Terminal, Attachment, AttachBackend, Events) {
    let (terminal, attachment) = greeted().await;
    let (sender, events) = mpsc::unbounded_channel();
    let backend = backend_of(&attachment, sender).await;
    (terminal, attachment, backend, events)
}

async fn next_request(events: &mut Events) -> Responder {
    match events.recv().await {
        Some(BackendEvent::Request(request)) => request.responder,
        _ => panic!("no request"),
    }
}

async fn next_note(events: &mut Events) -> String {
    loop {
        match events.recv().await {
            Some(BackendEvent::Note(note)) => return note,
            Some(BackendEvent::AskedBy(_)) => {}
            _ => panic!("no note"),
        }
    }
}

#[tokio::test]
async fn the_greeting_names_the_session() {
    let (mut terminal, attachment, _backend, _events) = attached().await;
    let greeting = &attachment.hello;
    assert_eq!(greeting.session_ref, REFERENCE);
    assert_eq!(greeting.shown_title(), "Fix the cart");
    assert_eq!(greeting.mode(), PermissionMode::AcceptEdits);
    let mut untitled = (**greeting).clone();
    untitled.title = " ".to_owned();
    assert_eq!(untitled.shown_title(), "shop");
    attachment.tell_state("offline", Some("session_in_use"));
    let state = terminal.hears().await;
    assert_eq!(state["method"], "attach/state");
    assert_eq!(
        state["params"],
        json!({ "state": "offline", "code": "session_in_use" })
    );
}

#[tokio::test(start_paused = true)]
async fn another_first_message_is_refused() {
    let prompt = json!({ "id": 7, "method": "session/prompt", "params": {} });
    for (first, error, answer) in [
        (
            hello(2, REFERENCE),
            AttachError::OtherProtocol,
            "protocol_not_supported",
        ),
        (hello(1, "short"), AttachError::BadHello, "bad_hello"),
        (
            hello(1, "0123456789 abcdef"),
            AttachError::BadHello,
            "bad_hello",
        ),
        (prompt, AttachError::BadHello, "bad_hello"),
    ] {
        let (mut terminal, reader, writer) = Terminal::new();
        terminal.says(first).await;
        assert_eq!(Attachment::accept(reader, writer).await.err(), Some(error));
        assert_eq!(terminal.hears().await["error"]["message"], answer);
    }
    let (_silent, reader, writer) = Terminal::new();
    let nothing = Attachment::accept(reader, writer).await;
    assert_eq!(nothing.err(), Some(AttachError::NoHello));
}

#[tokio::test(start_paused = true)]
async fn an_answer_in_the_chat_reaches_the_terminal_once() {
    let (mut terminal, _attachment, _backend, mut events) = attached().await;
    terminal.asks(json!("r-1")).await;
    let responder = next_request(&mut events).await;
    responder.answer(Answer::Permission(true));
    let answer = terminal.hears().await;
    assert_eq!(
        (&answer["id"], &answer["result"]),
        (&json!("r-1"), &json!({ "allow": true }))
    );
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn an_answer_in_the_terminal_withdraws_only_its_own_request() {
    let (mut terminal, _attachment, _backend, mut events) = attached().await;
    terminal.asks(json!(1)).await;
    terminal.asks(json!(2)).await;
    let (first, second) = (
        next_request(&mut events).await,
        next_request(&mut events).await,
    );
    terminal
        .tells("attach/requestResolved", json!({ "id": 1 }))
        .await;
    terminal.hears_nothing().await;
    assert!(first.is_withdrawn() && !second.is_withdrawn());
    first.answer(Answer::Permission(true));
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn the_bridge_never_answers_for_the_person() {
    let (mut terminal, _attachment, backend, mut events) = attached().await;
    terminal.asks(json!(1)).await;
    next_request(&mut events).await.answer(Answer::Decline);
    terminal.asks(json!(2)).await;
    drop(next_request(&mut events).await);
    terminal.asks(json!(3)).await;
    let _open = next_request(&mut events).await;
    drop(backend);
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn prompts_go_both_ways_and_the_chats_own_do_not_come_back() {
    let (mut terminal, _attachment, backend, mut events) = attached().await;
    for (origin, words) in [
        ("remote", "a"),
        ("agent", "b"),
        ("terminal", "c"),
        ("schedule", "d"),
    ] {
        let prompt = json!({ "id": words, "origin": origin, "text": words });
        terminal.tells("attach/prompt", prompt).await;
    }
    terminal
        .tells("attach/note", json!({ "text": "Model: big." }))
        .await;
    let Some(BackendEvent::PromptBegan(text)) = events.recv().await else {
        panic!("the chat's own prompt began");
    };
    assert_eq!(text, "a");
    assert_eq!(next_note(&mut events).await, "From the terminal:\nc");
    assert_eq!(next_note(&mut events).await, "From a schedule:\nd");
    assert_eq!(next_note(&mut events).await, "Model: big.");

    let prompt = tokio::spawn(async move { backend.prompt("go on").await });
    let call = terminal.hears().await;
    assert_eq!(call["method"], "session/prompt");
    assert_eq!(call["params"]["text"], "go on");
    assert!(call["params"]["promptId"].is_string());
    terminal
        .says(json!({ "id": call["id"], "result": { "ok": true } }))
        .await;
    assert!(prompt.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_new_backend_reads_what_came_after_the_old_one() {
    let (mut terminal, attachment, backend, mut events) = attached().await;
    terminal
        .tells("attach/note", json!({ "text": "one" }))
        .await;
    assert_eq!(next_note(&mut events).await, "one");
    drop(backend);
    terminal
        .tells("attach/note", json!({ "text": "two" }))
        .await;
    let (sender, mut events) = mpsc::unbounded_channel();
    let _backend = backend_of(&attachment, sender).await;
    assert_eq!(next_note(&mut events).await, "two");
    drop(terminal);
    attachment.closed().await;
}

#[tokio::test(start_paused = true)]
async fn the_chat_gets_what_it_missed_before_anything_new_and_only_once() {
    let (mut terminal, attachment) = greeted().await;
    terminal
        .tells("attach/note", json!({ "text": "new" }))
        .await;
    let progress = no_progress();
    progress.reached("e1".into());
    progress.finish();
    let (sender, mut events) = mpsc::unbounded_channel();
    let backend = AttachBackend::new(&attachment, Arc::clone(&progress), sender);
    let starting = tokio::spawn(async move {
        backend.start(start_options()).await.unwrap();
        backend
    });
    let asked = terminal.hears().await;
    assert_eq!(asked["method"], "session/getHistory");
    assert_eq!(asked["params"], json!({ "afterId": "e1", "limit": 50 }));
    let entry = json!({ "id": "e2", "role": "assistant", "text": "Fixed." });
    terminal
        .says(json!({ "id": asked["id"], "result": { "entries": [entry] } }))
        .await;
    let backend = starting.await.unwrap();
    assert_eq!(
        next_note(&mut events).await,
        "While this chat was offline:\n\nCoda: Fixed."
    );
    assert_eq!(next_note(&mut events).await, "new");
    progress.finish();
    assert_eq!(progress.last().as_deref(), Some("e2"));

    // It asks once.
    backend.start(start_options()).await.unwrap();
    terminal.hears_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn images_go_with_the_prompt_when_the_session_takes_them() {
    let (mut terminal, _attachment, backend, _events) = attached().await;
    assert!(backend.accepts_images() && backend.steers_images());
    let image = PromptImage {
        media_type: "image/png".into(),
        bytes: b"abc".to_vec(),
    };
    tokio::spawn(async move { backend.steer_with_images("look", &[image]).await });
    let steer = terminal.hears().await;
    assert_eq!(steer["method"], "session/steer");
    assert_eq!(steer["params"]["text"], "look");
    let images = json!([{ "mediaType": "image/png", "base64": "YWJj" }]);
    assert_eq!(steer["params"]["images"], images);
}

#[tokio::test(start_paused = true)]
async fn the_program_gets_the_tools_as_an_mcp_server() {
    let (mut terminal, attachment, _backend, _events) = attached().await;
    attachment.offer_tools(&ToolsLink {
        endpoint: "pipe".into(),
        token: "secret".into(),
        exe: "bridge.exe".into(),
        dir: "/unused".into(),
    });
    let offered = terminal.hears().await;
    assert_eq!(offered["method"], "attach/tools");
    assert_eq!(
        offered["params"],
        json!({ "name": "push", "command": "bridge.exe", "args": ["tools-mcp"], "env": {
            "PUSH_BRIDGE_TOOLS": "pipe",
            "PUSH_BRIDGE_TOOLS_TOKEN": "secret",
            "PUSH_BRIDGE_TOOLS_SESSION": "1",
        } })
    );
}

/// A mode that cannot be read is no promise that somebody is asked.
#[test]
fn an_unknown_mode_counts_as_one_without_approvals() {
    let params = json!({ "protocolVersion": 1, "sessionRef": REFERENCE, "folder": "/f" });
    let hello: Hello = serde_json::from_value(params).unwrap();
    assert_eq!(hello.mode(), PermissionMode::BypassPermissions);
}

#[tokio::test(start_paused = true)]
async fn without_a_history_the_chat_says_so_and_the_next_run_asks_again() {
    let (mut terminal, attachment) = greeted().await;
    let progress = no_progress();
    let (sender, mut events) = mpsc::unbounded_channel();
    let backend = AttachBackend::new(&attachment, Arc::clone(&progress), sender);
    tokio::spawn(async move {
        backend.start(start_options()).await.unwrap();
        std::future::pending::<()>().await;
    });
    for _ in 0..history::HISTORY_TRIES {
        let asked = terminal.hears().await;
        assert_eq!(asked["method"], "session/getHistory");
        let busy = json!({ "id": asked["id"], "error": { "code": -1, "message": "busy" } });
        terminal.says(busy).await;
    }
    let note = next_note(&mut events).await;
    assert!(note.ends_with("only in the terminal."), "{note}");
    terminal.tells("attach/entry", json!({ "id": "e5" })).await;
    terminal.tells("attach/note", json!({ "text": "on" })).await;
    assert_eq!(next_note(&mut events).await, "on");
    progress.finish();
    assert_eq!(progress.last(), None);
}

#[tokio::test(start_paused = true)]
async fn the_answer_to_the_greeting_says_what_is_offered() {
    let (mut terminal, reader, writer) = Terminal::new();
    terminal.says(hello(1, REFERENCE)).await;
    let attachment = Attachment::accept(reader, writer).await.unwrap();
    let answer = terminal.hears().await;
    let features = json!(["title", "sender", "gate", "delivery", "longTexts"]);
    assert_eq!(
        answer["result"],
        json!({ "protocolVersion": 1, "features": features })
    );
    assert!(!attachment.hello.gates_sessions, "a program from before it");
    let (_terminal, attachment) = greeted_as(json!({ "gatesSessions": true })).await;
    assert!(attachment.hello.gates_sessions);
}

/// What `titles` got last, once the reader had time.
async fn title_now(titles: &watch::Receiver<Option<String>>) -> Option<String> {
    tokio::time::sleep(Duration::from_millis(1)).await;
    titles.borrow().clone()
}

#[tokio::test(start_paused = true)]
async fn a_new_title_is_cleaned_and_an_empty_one_changes_nothing() {
    let (mut terminal, attachment, _backend, _events) = attached().await;
    let titles = attachment.titles();
    assert_eq!(
        title_now(&titles).await,
        None,
        "the greeting's title is no change"
    );
    let given = json!({ "title": "  Fix \n the\u{202e} cart\u{7} " });
    terminal.tells("attach/title", given).await;
    assert_eq!(title_now(&titles).await.as_deref(), Some("Fix the cart"));
    for nothing in [
        json!({ "title": " \n " }),
        json!({ "title": "\u{202e}" }),
        json!({}),
        json!({ "title": 7 }),
    ] {
        terminal.tells("attach/title", nothing).await;
    }
    assert_eq!(title_now(&titles).await.as_deref(), Some("Fix the cart"));
}

/// Whether the mode is known goes with the mode, in the same event. What the backend says apart
/// from that is about the greeting, so nobody can mix a new fact with an old mode.
#[tokio::test]
async fn a_change_says_itself_whether_its_mode_is_known() {
    let (mut terminal, attachment) = greeted_as(json!({ "permissionMode": "newer" })).await;
    let (sender, mut events) = mpsc::unbounded_channel();
    let backend = backend_of(&attachment, sender).await;
    assert!(!backend.is_mode_known());
    for mode in ["default", "newest"] {
        let approvals = json!({ "permissionMode": mode, "hasGoal": false });
        terminal.tells("attach/approvals", approvals).await;
        let event = events.recv().await.unwrap();
        assert!(!backend.is_mode_known(), "that was the greeting");
        let shown = if mode == "default" { mode } else { "unknown" };
        let expected = format!("ApprovalsChanged({shown}, goal: false)");
        assert_eq!(format!("{event:?}"), expected);
    }
}

/// A program that passes `event/activity` on can begin to do so in the middle of a turn.
#[tokio::test(start_paused = true)]
async fn an_activity_after_the_first_output_opens_no_second_turn() {
    let (mut terminal, _attachment, _backend, mut events) = attached().await;
    let text = json!({ "delta": "Done." });
    terminal.tells("event/assistantText", text).await;
    let activity = json!({ "turnId": "t1", "phase": "responding" });
    terminal.tells("event/activity", activity).await;
    let ended = json!({ "turnId": "t1", "interrupted": false });
    terminal
        .tells("event/turnComplete", json!({ "interrupted": false }))
        .await;
    terminal.tells("event/turnEnded", ended).await;
    terminal.hears_nothing().await;

    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(format!("{event:?}"));
    }
    let count = |name: &str| seen.iter().filter(|event| event.starts_with(name)).count();
    assert_eq!(
        (count("TurnStarted"), count("TurnEnded")),
        (1, 1),
        "{seen:?}"
    );
}

/// What the chat sees of the turns in `messages`: how many began, and how many ended.
async fn turns_of(messages: Vec<(&str, Value)>) -> (usize, usize) {
    let (mut terminal, _attachment, _backend, mut events) = attached().await;
    for (method, params) in messages {
        terminal.tells(method, params).await;
    }
    terminal.hears_nothing().await;
    let (mut began, mut ended) = (0, 0);
    while let Ok(event) = events.try_recv() {
        match event {
            BackendEvent::TurnStarted { .. } => began += 1,
            BackendEvent::TurnEnded { .. } => ended += 1,
            _ => {}
        }
    }
    (began, ended)
}

fn activity(turn: &str, phase: &str) -> (&'static str, Value) {
    ("event/activity", json!({ "turnId": turn, "phase": phase }))
}

fn turn_ended(turn: &str) -> (&'static str, Value) {
    (
        "event/turnEnded",
        json!({ "turnId": turn, "interrupted": false }),
    )
}

#[tokio::test(start_paused = true)]
async fn each_turn_that_the_program_tells_begins_and_ends_once() {
    let text = || ("event/assistantText", json!({ "delta": "Done." }));
    let complete = || ("event/turnComplete", json!({ "interrupted": false }));
    for (case, messages, seen) in [
        (
            "a prompt without a turn of the engine",
            vec![activity("none", "preparing"), turn_ended("none")],
            (1, 1),
        ),
        (
            "a compaction that is no reply",
            vec![activity("c", "compacting"), turn_ended("c")],
            (0, 0),
        ),
        (
            "connected while the turn compacts",
            vec![
                activity("t", "compacting"),
                activity("t", "waitingForModel"),
                text(),
                complete(),
                turn_ended("t"),
            ],
            (1, 1),
        ),
        (
            "connected after the last activity",
            vec![text(), complete(), turn_ended("t")],
            (1, 1),
        ),
        (
            "connected in the last words",
            vec![text(), turn_ended("t")],
            (1, 1),
        ),
    ] {
        assert_eq!(turns_of(messages).await, seen, "{case}");
    }
}
