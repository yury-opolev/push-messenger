//! `attach` over the real client: a program that plays Coda's terminal, and the fake servers.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use push_bridge::attach::{Refused, Server, serve};
use push_bridge::coda::backend::attach::Attachment;
use push_bridge::coda::framing::{FrameReader, write_frame};
use push_bridge::computer::Computer;
use push_bridge::config::KeyStorage;
use push_sdk::testing::{AgentServer, FakeAuth, REFUSED_SESSION};
use push_sdk::{ConversationId, UserId};
use serde_json::{Value, json};
use tokio::io::{DuplexStream, duplex};
use tokio::task::JoinHandle;

const REFERENCE: &str = "0123456789abcdef";
const LONG: Duration = Duration::from_secs(20);

struct World {
    auth: FakeAuth,
    server: AgentServer,
    folder: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl World {
    async fn new() -> Self {
        let auth = FakeAuth::start().await;
        let server = AgentServer::start(auth.identity.clone()).await;
        let folder = std::env::temp_dir().join(format!("push-attach-{}", UserId::new()));
        std::fs::create_dir_all(&folder).unwrap();
        Self {
            auth,
            server,
            folder,
        }
    }

    fn computer(&self) -> Computer {
        Computer::new(&self.auth.url, &self.folder, KeyStorage::SoftwareFile).unwrap()
    }

    /// A program starts the bridge for the session `reference`.
    async fn attach(&self, reference: &str) -> Terminal {
        let (ours, theirs_in) = duplex(1 << 16);
        let (mut theirs_out, ours_in) = duplex(1 << 16);
        let hello = json!({ "id": 1, "method": "attach/hello", "params": {
            "protocolVersion": 1, "sessionRef": reference, "folder": self.folder,
            "title": "Shop",
        } });
        write_frame(&mut theirs_out, &hello).await.unwrap();
        let (computer, socket_url) = (self.computer(), Some(self.server.url.clone()));
        let bridge = tokio::spawn(async move {
            let attachment = Attachment::accept(ours_in, ours).await.unwrap();
            let computer = &computer;
            serve(
                &attachment,
                &Server {
                    computer,
                    socket_url,
                    sign_in_gap: Duration::from_secs(1),
                },
            )
            .await
        });
        Terminal {
            frames: FrameReader::new(theirs_in),
            writer: theirs_out,
            bridge,
        }
    }
}

struct Terminal {
    frames: FrameReader<DuplexStream>,
    writer: DuplexStream,
    bridge: JoinHandle<Result<(), Refused>>,
}

impl Terminal {
    /// The next message with `method`.
    async fn hears(&mut self, method: &str) -> Value {
        let next = async {
            loop {
                let frame = self.frames.next().await.unwrap().expect("a frame");
                if frame["method"] == method {
                    return frame;
                }
            }
        };
        let heard = tokio::time::timeout(LONG, next).await;
        heard.unwrap_or_else(|_| panic!("no {method}"))
    }

    async fn is_told(&mut self, state: &str) -> Value {
        loop {
            let told = self.hears("attach/state").await;
            if told["params"]["state"] == state {
                return told["params"]["code"].clone();
            }
        }
    }

    async fn tells(&mut self, method: &str, params: Value) {
        let message = json!({ "method": method, "params": params });
        write_frame(&mut self.writer, &message).await.unwrap();
    }

    async fn answers(&mut self, asked: &Value, result: Value) {
        let message = json!({ "id": asked["id"], "result": result });
        write_frame(&mut self.writer, &message).await.unwrap();
    }

    /// The program ends.
    async fn ends(self) -> Result<(), Refused> {
        drop((self.frames, self.writer));
        tokio::time::timeout(LONG, self.bridge)
            .await
            .unwrap()
            .unwrap()
    }
}

/// Waits until the agent sent `text` in `chat`.
async fn sent(server: &AgentServer, chat: ConversationId, text: &str) {
    for _ in 0..200 {
        let bodies = [server.sent_in(chat), server.edits_in(chat)].concat();
        if bodies.iter().any(|body| body.contains(text)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{text} was not sent");
}

#[tokio::test]
async fn a_session_is_served_until_its_program_ends() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    assert_eq!(connected.unwrap()["ok"], true);
    let owner = push_sdk::testing::profiles::owner();
    let chat = world.server.new_direct(owner);

    let mut terminal = world.attach(REFERENCE).await;
    // The history is asked for first, and the first time it is short.
    let asked = terminal.hears("session/getHistory").await;
    assert_eq!(asked["params"], json!({ "afterId": null, "limit": 10 }));
    terminal
        .answers(
            &asked,
            json!({ "entries": [
            { "id": "e1", "role": "user", "origin": "terminal", "text": "an old prompt" },
        ] }),
        )
        .await;
    sent(&world.server, chat, "an old prompt").await;
    world.server.write(chat, owner, "fix the cart");
    let prompt = terminal.hears("session/prompt").await;
    assert_eq!(prompt["params"]["text"], "fix the cart");

    let typed = json!({ "id": "p1", "origin": "terminal", "text": "and the shop" });
    terminal.tells("attach/prompt", typed).await;
    sent(&world.server, chat, "and the shop").await;

    // The connection drops and comes back by itself.
    world.server.go_away();
    assert_eq!(terminal.is_told("offline").await, "server_away");
    world.server.come_back();
    terminal.is_told("online").await;

    // What the program says last still arrives, and the next run asks for what follows.
    terminal
        .tells("attach/note", json!({ "text": "Model: big." }))
        .await;
    terminal.tells("attach/entry", json!({ "id": "e9" })).await;
    assert_eq!(terminal.ends().await, Ok(()));
    sent(&world.server, chat, "Model: big.").await;
    // Nothing of this run stays on the server.
    assert_eq!(world.auth.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(world.auth.revocations.load(Ordering::SeqCst), 1);
    let mut again = world.attach(REFERENCE).await;
    let asked = again.hears("session/getHistory").await;
    assert_eq!(asked["params"], json!({ "afterId": "e9", "limit": 50 }));
    assert_eq!(again.ends().await, Ok(()));
}

#[tokio::test]
async fn the_program_hears_why_the_session_cannot_be_served() {
    let world = World::new().await;
    let mut terminal = world.attach(REFERENCE).await;
    assert_eq!(terminal.is_told("failed").await, "not_connected");
    assert_eq!(terminal.ends().await, Err(Refused("not_connected".into())));

    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    for code in [
        "owner_sign_in_needed",
        "computer_disconnected",
        "computer_expired",
        "session_limit",
    ] {
        let mut terminal = world.attach(&format!("{REFUSED_SESSION}{code}")).await;
        assert_eq!(terminal.is_told("failed").await, code);
        assert_eq!(terminal.ends().await, Err(Refused(code.into())));
    }
}

#[tokio::test]
async fn a_server_that_is_away_is_tried_again_until_the_program_ends() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let busy = format!("{REFUSED_SESSION}unavailable");
    let mut terminal = world.attach(&busy).await;
    assert_eq!(terminal.is_told("offline").await, "server_away");
    assert_eq!(terminal.is_told("offline").await, "server_away");
    assert_eq!(terminal.ends().await, Ok(()));
}

/// The program itself, over real pipes: the refusal arrives before the process ends.
#[tokio::test]
async fn another_version_of_the_protocol_is_refused_in_words() {
    use tokio::process::Command;

    let world = World::new().await;
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_push-agent-bridge"))
        .args(["attach", "--server", "https://chat.example.com", "--dir"])
        .arg(&world.folder)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let hello = json!({ "id": 1, "method": "attach/hello", "params": { "protocolVersion": 2 } });
    write_frame(&mut input, &hello).await.unwrap();
    let mut frames = FrameReader::new(bridge.stdout.take().unwrap());
    let answer = tokio::time::timeout(LONG, frames.next()).await.unwrap();
    let answer = answer.unwrap().expect("an answer");
    assert_eq!(answer["error"]["message"], "protocol_not_supported");
    drop(input);
    let ended = tokio::time::timeout(LONG, bridge.wait()).await.unwrap();
    assert_eq!(ended.unwrap().code(), Some(1));
}

/// The answer to `session/getHistory` of a session with nothing to show.
async fn no_history(terminal: &mut Terminal) {
    let asked = terminal.hears("session/getHistory").await;
    terminal.answers(&asked, json!({ "entries": [] })).await;
}

/// The sign-in ends after a day. The bridge that knows the open cards and the approvals goes on.
#[tokio::test]
async fn a_new_sign_in_loses_nothing_that_the_bridge_knew() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let owner = push_sdk::testing::profiles::owner();
    let sibling = push_sdk::testing::profiles::other_own_agent();
    world.server.accept_contact(sibling);
    let chat = world.server.new_direct(owner);
    let agents = world.server.new_direct(sibling);
    let mut terminal = world.attach(REFERENCE).await;
    no_history(&mut terminal).await;
    let off = json!({ "permissionMode": "bypassPermissions" });
    terminal.tells("attach/approvals", off).await;
    let params = json!({ "question": "Which one?", "options": [], "allowFreeText": true });
    let question = json!({ "id": "q-1", "method": "request/question", "params": params });
    write_frame(&mut terminal.writer, &question).await.unwrap();
    sent(&world.server, chat, "Which one?").await;

    world.server.kick(4001);
    assert_eq!(terminal.is_told("offline").await, "signed_out");
    terminal
        .tells("attach/note", json!({ "text": "said meanwhile" }))
        .await;
    terminal.is_told("online").await;
    sent(&world.server, chat, "said meanwhile").await;
    assert_eq!(world.auth.registrations.load(Ordering::SeqCst), 2);

    // Approvals are still off, so the other agent is held back. The card still takes an answer.
    world.server.write(agents, sibling, "do it");
    tokio::time::sleep(Duration::from_secs(1)).await;
    world.server.write(chat, owner, "the red one");
    let answer = async {
        loop {
            let frame = terminal.frames.next().await.unwrap().expect("a frame");
            assert_ne!(frame["params"]["origin"], "agent", "{frame}");
            if frame["id"] == "q-1" {
                return frame["result"]["answer"].clone();
            }
        }
    };
    assert_eq!(
        tokio::time::timeout(LONG, answer).await.unwrap(),
        "the red one"
    );
    assert_eq!(terminal.ends().await, Ok(()));
}

#[tokio::test]
async fn a_gateway_that_is_away_costs_one_device() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    world.server.go_away();
    let mut terminal = world.attach(REFERENCE).await;
    for _ in 0..3 {
        assert_eq!(terminal.is_told("offline").await, "server_away");
    }
    world.server.come_back();
    no_history(&mut terminal).await;
    assert_eq!(world.auth.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(terminal.ends().await, Ok(()));
    assert_eq!(world.auth.revocations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_session_that_is_open_elsewhere_is_refused_at_once() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    world.server.refuse_connections(4008);
    let mut terminal = world.attach(REFERENCE).await;
    assert_eq!(terminal.is_told("failed").await, "session_in_use");
    assert_eq!(terminal.ends().await, Err(Refused("session_in_use".into())));
}

/// The owner deletes the chat while the terminal is open. The same session then has a new agent,
/// and nothing of the old chat may count for it.
#[tokio::test]
async fn a_deleted_session_ends_and_the_next_run_starts_a_new_chat() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let owner = push_sdk::testing::profiles::owner();
    let chat = world.server.new_direct(owner);
    let mut terminal = world.attach(REFERENCE).await;
    no_history(&mut terminal).await;
    terminal.tells("attach/entry", json!({ "id": "e9" })).await;
    tokio::time::sleep(Duration::from_secs(7)).await;

    world.auth.identity.lock().unwrap().0 = UserId::new();
    world.server.kick(4003);
    assert_eq!(terminal.is_told("failed").await, "session_deleted");
    let ended = terminal.ends().await;
    assert_eq!(ended, Err(Refused("session_deleted".into())));

    let mut again = world.attach(REFERENCE).await;
    let asked = again.hears("session/getHistory").await;
    assert_eq!(asked["params"], json!({ "afterId": null, "limit": 10 }));
    // Closed before the history came: the owner hears nothing about it.
    assert_eq!(again.ends().await, Ok(()));
    let bodies = world.server.sent_in(chat).join(" ");
    assert!(!bodies.contains("only in the terminal"), "{bodies}");
}

/// After a lost connection the server may still hold the place of this very bridge.
#[tokio::test]
async fn a_session_that_was_online_waits_for_its_own_place() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let mut terminal = world.attach(REFERENCE).await;
    no_history(&mut terminal).await;
    for _ in 0..2 {
        world.server.kick(4008);
        assert_eq!(terminal.is_told("offline").await, "session_in_use");
        terminal.is_told("online").await;
    }
    world.server.refuse_connections(4008);
    world.server.kick(4008);
    assert_eq!(terminal.is_told("failed").await, "session_in_use");
    assert_eq!(world.auth.registrations.load(Ordering::SeqCst), 1);
}

/// The command as the program starts it, with the reason for a person at the end.
#[tokio::test]
async fn the_command_says_why_it_ended() {
    let world = World::new().await;
    let run = async |server: &str, hello: Value, is_logged: bool| {
        let (mut input, reader) = duplex(1 << 16);
        let (writer, output) = duplex(1 << 16);
        write_frame(&mut input, &hello).await.unwrap();
        let log = move |folder: &std::path::Path| {
            assert!(folder.ends_with(REFERENCE));
            is_logged
                .then_some(())
                .ok_or_else(|| std::io::ErrorKind::PermissionDenied.into())
        };
        drop(input);
        let ended = push_bridge::attach::run((reader, writer), (&world.folder, server), log).await;
        drop(output);
        ended.unwrap_err()
    };
    let hello = json!({ "id": 1, "method": "attach/hello", "params": {
        "protocolVersion": 1, "sessionRef": REFERENCE, "folder": world.folder,
    } });
    let server = "https://chat.example.com";
    let ended = run("http://chat.example.com", hello.clone(), true).await;
    assert_eq!(ended, "the server's address is not usable");
    let ended = run(server, json!({ "id": 1, "method": "other" }), true).await;
    assert_eq!(ended, "the first message is not a good attach/hello");
    let ended = run(server, hello.clone(), false).await;
    assert!(ended.starts_with("the log cannot be opened"), "{ended}");
    let ended = run(server, hello, true).await;
    assert_eq!(ended, "attach ended (not_connected)");
}

/// Waits until the session has given itself `names`, in this order.
async fn is_named(world: &World, names: &[&str]) {
    let me = world.auth.identity.lock().unwrap().0;
    for _ in 0..400 {
        if push_sdk::testing::profiles::names_of(me) == names {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{:?}", push_sdk::testing::profiles::names_of(me));
}

#[tokio::test]
async fn the_session_renames_itself_online_and_offline() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let mut terminal = world.attach(REFERENCE).await;
    no_history(&mut terminal).await;
    let named = |name: &str| json!({ "title": name });
    terminal
        .tells("attach/title", named(" Fix\n the cart\u{202e} "))
        .await;
    is_named(&world, &["Fix the cart"]).await;

    world.server.go_away();
    assert_eq!(terminal.is_told("offline").await, "server_away");
    terminal.tells("attach/title", named("Lost")).await;
    terminal.tells("attach/title", named("Shop")).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    is_named(&world, &["Fix the cart"]).await;
    world.server.come_back();
    terminal.is_told("online").await;
    is_named(&world, &["Fix the cart", "Shop"]).await;

    // A refusal ends nothing.
    let refused = push_sdk::testing::profiles::REFUSED_NAME;
    terminal.tells("attach/title", named(refused)).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    terminal.tells("attach/title", named("Last")).await;
    is_named(&world, &["Fix the cart", "Shop", "Last"]).await;
    assert_eq!(terminal.ends().await, Ok(()));
}

/// Two sessions over the real client: what one says about its approvals, and what it hears.
#[tokio::test]
async fn another_session_is_named_by_the_server_and_hears_what_became_of_its_text() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let session = push_sdk::testing::profiles::other_session();
    world.server.accept_contact(session);
    let chat = world.server.new_direct(session);
    // The greeting has no mode, so nothing comes in. But the bridge does not say that this
    // session works without approvals: it does not know that.
    let mut terminal = world.attach(REFERENCE).await;
    no_history(&mut terminal).await;
    world.server.write_stated(chat, (session, true), "do it");
    let told = terminal.hears("attach/refused").await;
    let other = json!({ "handle": "s-other", "title": "Other session" });
    assert_eq!(told["params"], other);
    sent(&world.server, chat, "approvals_off").await;
    assert_eq!(world.server.stated_in(chat), [Some(false)]);

    let on = json!({ "permissionMode": "default", "hasGoal": false });
    terminal.tells("attach/approvals", on).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    world.server.write_stated(chat, (session, true), "and now?");
    let prompt = terminal.hears("session/prompt").await;
    let sender = json!({
        "handle": "s-other", "title": "Other session", "isSession": true, "approvalsOff": true,
    });
    assert_eq!(prompt["params"]["sender"], sender);
    for state in ["waiting", "taken"] {
        let report = json!({ "promptId": prompt["params"]["promptId"], "state": state });
        terminal.tells("attach/promptState", report).await;
    }
    sent(&world.server, chat, "taken").await;
    assert_eq!(
        world.server.stated_in(chat),
        [Some(false), Some(false), Some(false)]
    );

    let params = json!({ "state": "waiting", "text": "-", "message": UserId::new() });
    let card = json!({ "tpl": "agent.delivery@1", "params": params, "fallback": "-" });
    world.server.write_card(chat, session, &card.to_string());
    let told = terminal.hears("attach/delivery").await;
    assert_eq!(told["params"]["state"], "waiting");
    assert_eq!(terminal.ends().await, Ok(()));
}

/// The owner did not decide before Coda ended. The next run gets the text again.
#[tokio::test]
async fn a_text_that_waits_survives_the_end_of_the_program() {
    let world = World::new().await;
    let connected = world.computer().connect_with_code("Desk", "typed").await;
    connected.unwrap();
    let session = push_sdk::testing::profiles::other_session();
    world.server.accept_contact(session);
    let chat = world.server.new_direct(session);
    let mut ids = Vec::new();
    for (run, state) in ["waiting", "refused"].into_iter().enumerate() {
        let mut terminal = world.attach(REFERENCE).await;
        no_history(&mut terminal).await;
        let on = json!({ "permissionMode": "default", "hasGoal": false });
        terminal.tells("attach/approvals", on).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        if run == 0 {
            world.server.write_stated(chat, (session, true), "do it");
        }
        let prompt = terminal.hears("session/prompt").await;
        let text = prompt["params"]["text"].as_str().unwrap();
        assert!(text.contains("do it"), "{text}");
        let id = prompt["params"]["promptId"].clone();
        let report = json!({ "promptId": id, "state": state });
        terminal.tells("attach/promptState", report).await;
        sent(&world.server, chat, state).await;
        ids.push(id);
        assert_eq!(terminal.ends().await, Ok(()));
    }
    assert_ne!(ids[0], ids[1]);
}
