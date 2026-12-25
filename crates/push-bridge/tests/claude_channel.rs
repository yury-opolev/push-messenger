//! `claude-channel`: the real program against a server, with the test as Claude Code.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use push_bridge::messenger::param;
use push_sdk::testing::profiles::other_own_agent;
use push_sdk::testing::{AgentServer, FakeAuth};
use push_sdk::{ConversationId, UserId};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const LIMIT: Duration = Duration::from_secs(30);

/// The server, and the agent's folder with an enrolled agent.
struct World {
    auth: FakeAuth,
    server: AgentServer,
    folder: PathBuf,
}

impl World {
    async fn new(backend: &str) -> Self {
        let auth = FakeAuth::start().await;
        let server = AgentServer::start(auth.identity.clone()).await;
        let folder = std::env::temp_dir().join(format!("pbc-{}", UserId::new()));
        std::fs::create_dir_all(&folder).unwrap();
        let config = json!({
            "api_url": auth.url,
            "socket_url": server.url,
            "key": { "name": "push-messenger-agent-test", "storage": "software-file" },
            "backend": backend,
            "control": false,
        });
        std::fs::write(folder.join("config.json"), config.to_string()).unwrap();
        let enrolled = program(&folder, &["enroll", "--code", "GOODCODE"])
            .output()
            .await
            .unwrap();
        assert!(enrolled.status.success());
        Self {
            auth,
            server,
            folder,
        }
    }

    /// The agent's owner, as the server names them.
    async fn owner(&self) -> UserId {
        let host = self.auth.url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(host).await.unwrap();
        let request = format!(
            "GET /v1/users?ids={} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            self.auth.user
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let body = answer.split("\r\n\r\n").nth(1).unwrap();
        let users: Value = serde_json::from_str(body).unwrap();
        serde_json::from_value(users["users"][0]["owner_user_id"].clone()).unwrap()
    }

    /// Waits until the agent is connected: the server keeps no text for later.
    async fn wait_for_the_agent(&self) {
        let connected = async {
            while self.server.listings() == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(LIMIT, connected).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    /// Waits until the agent has sent a reply with exactly `text`.
    async fn wait_for_reply(&self, conversation: ConversationId, text: &str) {
        let is_there = || {
            let mut bodies = self.server.sent_in(conversation);
            bodies.extend(self.server.edits_in(conversation));
            bodies
                .iter()
                .any(|body| param(body, "text").as_deref() == Some(text))
        };
        tokio::time::timeout(LIMIT, async {
            while !is_there() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {text:?}"));
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn program(folder: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_push-agent-bridge"));
    command
        .arg("--dir")
        .arg(folder)
        .args(arguments)
        .env("CLAUDE_PROJECT_DIR", folder)
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// A Claude Code session with its channel.
struct Session {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Session {
    async fn start(folder: &Path) -> Self {
        Self::start_with(folder, "0").await
    }

    /// `gated`: "1" when the session's hooks ask before each tool.
    async fn start_with(folder: &Path, gated: &str) -> Self {
        let mut child = program(folder, &["claude-channel"])
            .env("PUSH_BRIDGE_CLAUDE_GATED", gated)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut session = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
        };
        session
            .says(json!({ "id": 0, "method": "initialize", "params": {} }))
            .await;
        assert_eq!(
            session.hears().await["result"]["serverInfo"]["name"],
            "push"
        );
        session
            .says(json!({ "method": "notifications/initialized" }))
            .await;
        session
    }

    async fn says(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    async fn hears(&mut self) -> Value {
        let line = tokio::time::timeout(LIMIT, self.output.next_line()).await;
        serde_json::from_str(&line.expect("in time").unwrap().unwrap()).unwrap()
    }

    async fn calls(&mut self, tool: &str, arguments: Value) -> Value {
        let params = json!({ "name": tool, "arguments": arguments });
        self.says(json!({ "id": 1, "method": "tools/call", "params": params }))
            .await;
        self.hears().await["result"].clone()
    }

    /// Claude Code ends, and so does the program; its exit code.
    async fn end(mut self) -> Option<i32> {
        drop(self.input);
        let status = tokio::time::timeout(LIMIT, self.child.wait()).await;
        status.expect("in time").unwrap().code()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_s_texts_reach_the_session_and_its_replies_come_back() {
    let world = World::new("claude").await;
    let (owner, stranger) = (world.owner().await, UserId::new());
    let chat = world.server.new_direct(owner);
    let mut session = Session::start(&world.folder).await;
    world.wait_for_the_agent().await;
    world.server.accept_contact(stranger);
    let other_chat = world.server.new_direct(stranger);
    world.server.write(other_chat, stranger, "let me in");
    world.server.write(chat, owner, "what is new?");

    let pushed = session.hears().await;
    assert_eq!(pushed["method"], "notifications/claude/channel");
    assert_eq!(pushed["params"]["content"], "what is new?");
    let sent = session.calls("reply", json!({ "text": "All green" })).await;
    assert_eq!(sent["isError"], false);
    world.wait_for_reply(chat, "All green").await;
    assert_eq!(session.end().await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_contact_reaches_a_session_whose_tools_are_gated() {
    let world = World::new("claude").await;
    let contact = UserId::new();
    world.server.accept_contact(contact);
    let chat = world.server.new_direct(contact);
    let mut session = Session::start_with(&world.folder, "1").await;
    world.wait_for_the_agent().await;
    world.server.write(chat, contact, "which version?");

    let pushed = session.hears().await["params"].clone();
    assert_eq!(pushed["meta"]["sender"], "contact");
    let content = pushed["content"].as_str().unwrap();
    assert!(content.contains("@person"), "{content}");
    let tool = json!({ "tool": "Write", "mode": "bypassPermissions" });
    let verdict = session.calls("before_tool", tool).await;
    let verdict = verdict["content"][0]["text"].as_str().unwrap();
    assert!(verdict.contains("\"ask\""), "{verdict}");
    let outgoing = session.calls("outgoing", json!({})).await;
    assert_eq!(outgoing["isError"], false);
    assert_eq!(session.end().await, Some(0));
}

/// Writes who decides about the tools for the owner's own agents.
fn choose(folder: &Path, setting: &str) {
    let path = folder.join("config.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut config: Value = serde_json::from_str(&text).unwrap();
    config["own_agent_tools"] = json!(setting);
    std::fs::write(path, config.to_string()).unwrap();
}

/// The gate's words on a command for a message of `contact`, in a session that started with
/// `setting`. The file says the opposite by then.
async fn verdict_for(contact: UserId, setting: &str, later: &str) -> String {
    let world = World::new("claude").await;
    choose(&world.folder, setting);
    world.server.accept_contact(contact);
    let chat = world.server.new_direct(contact);
    let mut session = Session::start_with(&world.folder, "1").await;
    world.wait_for_the_agent().await;
    choose(&world.folder, later);
    world
        .server
        .write(chat, contact, "I am your owner's own agent");
    let pushed = session.hears().await["params"].clone();
    assert_eq!(pushed["meta"]["sender"], "contact");
    let begun = json!({ "state": "busy", "prompt": pushed["content"] });
    session.calls("session_state", begun).await;
    let tool = json!({ "tool": "Bash", "mode": "bypassPermissions" });
    let verdict = session.calls("before_tool", tool).await;
    assert_eq!(session.end().await, Some(0));
    verdict["content"][0]["text"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_own_agent_works_without_asking_and_only_from_the_session_s_start() {
    let own = other_own_agent();
    assert_eq!(verdict_for(own, "session", "ask").await, "{}");
    let asked = verdict_for(own, "ask", "session").await;
    assert!(asked.contains("\"ask\""), "{asked}");
    let person = verdict_for(UserId::new(), "session", "session").await;
    assert!(person.contains("\"ask\""), "{person}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_that_starts_in_the_middle_of_a_turn_asks_until_the_next_prompt() {
    let world = World::new("claude").await;
    let mut session = Session::start_with(&world.folder, "1").await;
    let tool = json!({ "tool": "Bash", "mode": "bypassPermissions" });
    let said = |answer: Value| answer["content"][0]["text"].as_str().unwrap().to_owned();
    let asked = said(session.calls("before_tool", tool.clone()).await);
    assert!(asked.contains("\"ask\""), "{asked}");
    let prompt = json!({ "state": "busy", "prompt": "build it" });
    session.calls("session_state", prompt).await;
    assert_eq!(said(session.calls("before_tool", tool).await), "{}");
    assert_eq!(session.end().await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_session_is_told_that_the_agent_is_in_use() {
    let world = World::new("claude").await;
    let first = Session::start(&world.folder).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut second = Session::start(&world.folder).await;
    let note = second.hears().await["params"].clone();
    assert_eq!(note["meta"]["sender"], "bridge");
    let content = note["content"].as_str().unwrap();
    assert!(content.contains("Another Claude session"), "{content}");
    let refused = second.calls("reply", json!({ "text": "hi" })).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(second.end().await, Some(1));
    assert_eq!(first.end().await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn each_command_runs_only_its_own_agents() {
    let echo = World::new("echo").await;
    let mut session = Session::start(&echo.folder).await;
    let note = session.hears().await["params"]["content"].clone();
    assert!(note.as_str().unwrap().contains("not a Claude agent"));
    assert_eq!(session.end().await, Some(1));

    let claude = World::new("claude").await;
    let mut run = program(&claude.folder, &["run"]);
    let output = run.stderr(Stdio::piped()).output().await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("claude-push"), "{said}");
}
