//! Sessions of one person that work together, whole stack (docs/agent-bridge.md, "Attach to a
//! session"): real auth-svc, worker, message-svc and gateway on PostgreSQL and Redis, and the real
//! bridge. Only the program at the end of the pipes is played. Docker must be running.

mod common;
#[path = "sessions/notifications.rs"]
mod notifications;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::{Containers, Stack};
use push_bridge::attach::{Refused, Server, serve};
use push_bridge::coda::backend::attach::Attachment;
use push_bridge::coda::framing::{FrameReader, write_frame};
use push_bridge::computer::Computer;
use push_bridge::config::KeyStorage;
use push_bridge::tools::mcp::{EndpointConnector, serve_tools};
use push_bridge::tools::schema::session_tools;
use push_bridge::tools::{ENDPOINT_ENV, TOKEN_ENV, parse_endpoint};
use push_load::accounts::Account as Credentials;
use push_sdk::{
    Client, Config, ConnectionState, ConversationId, Event, Events, MemorySecretStore, Message,
    Platform,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::task::JoinHandle;

const WAIT: Duration = Duration::from_secs(60);
const QUIET: Duration = Duration::from_secs(4);

/// Asks `look` until it has something.
async fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let looking = async {
        loop {
            if let Some(found) = look() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let found = tokio::time::timeout(WAIT, looking).await;
    found.unwrap_or_else(|_| panic!("{what} did not come"))
}

/// A person's app.
struct Person {
    client: Client,
    _events: Events,
    token: String,
}

impl Person {
    async fn sign_in(stack: &Stack, credentials: &Credentials) -> Self {
        let mut config = Config::new(&stack.auth_url, &stack.socket_url, ":memory:");
        config.allow_insecure_transport = true;
        config.agent_actions = true;
        let (client, mut events) =
            Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        let (email, password) = (&credentials.email, &credentials.password);
        let signed_in = client.sign_in(email, password, "Phone", Platform::Desktop);
        signed_in.await.unwrap();
        client.connect().unwrap();
        let connected = async {
            while !matches!(
                events.next().await,
                Some(Event::ConnectionStateChanged(ConnectionState::Connected))
            ) {}
        };
        tokio::time::timeout(WAIT, connected).await.unwrap();
        Self {
            token: access_token(stack, credentials).await,
            client,
            _events: events,
        }
    }

    /// The chat with the session that is called `title`.
    async fn chat(&self, title: &str) -> ConversationId {
        let looking = async {
            loop {
                let chats = self.client.list_conversations().await.unwrap();
                let peers = chats
                    .iter()
                    .filter_map(|chat| chat.peer)
                    .collect::<Vec<_>>();
                let profiles = self.client.profiles(peers).await.unwrap_or_default();
                let agent = profiles.iter().find(|one| one.display_name == title);
                let agent = agent.map(|agent| agent.user_id);
                if let Some(chat) = chats
                    .iter()
                    .find(|chat| agent.is_some() && chat.peer == agent)
                {
                    return chat.id;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        tokio::time::timeout(WAIT, looking).await.expect("the chat")
    }

    fn messages(&self, chat: ConversationId) -> Vec<Message> {
        self.client.messages(chat, None, 100).unwrap()
    }

    /// The message with `words`, as it is now.
    async fn reads(&self, chat: ConversationId, words: &str) -> Message {
        until(words, || {
            let has = |message: &Message| {
                message
                    .body
                    .as_deref()
                    .is_some_and(|body| body.contains(words))
            };
            self.messages(chat).into_iter().find(has)
        })
        .await
    }
}

/// The access token of another device of the person.
async fn access_token(stack: &Stack, credentials: &Credentials) -> String {
    let http = reqwest::Client::new();
    let login = json!({ "email": credentials.email, "password": credentials.password });
    let login = http
        .post(format!("{}/v1/auth/login", stack.auth_url))
        .json(&login);
    let login: Value = login.send().await.unwrap().json().await.unwrap();
    let device =
        json!({ "registration_id": uuid::Uuid::now_v7(), "name": "Web", "platform": "web" });
    let device = http
        .post(format!("{}/v1/devices", stack.auth_url))
        .json(&device);
    let device = device.bearer_auth(login["registration_token"].as_str().unwrap());
    let device: Value = device.send().await.unwrap().json().await.unwrap();
    device["access_token"].as_str().unwrap().to_owned()
}

/// A connected computer of a person.
struct Home {
    stack: Stack,
    _containers: Containers,
    owner: Person,
    stranger: Person,
    folder: PathBuf,
    database_url: String,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Home {
    async fn new() -> Self {
        Self::on(common::password_datastores().await).await
    }

    async fn on((mut datastores, containers): (common::Datastores, Containers)) -> Self {
        let more = [
            ("PUSH_COMPUTERS", "1"),
            ("PUSH_COMPUTER_WEB_URL", "https://web.test"),
        ];
        let more = more.map(|(name, value)| (name.to_owned(), value.to_owned()));
        datastores.auth.extend(more);
        let database = datastores.message_svc.iter();
        let database = database.filter(|(name, _)| name == "PUSH_DATABASE_URL");
        let database_url = database.map(|(_, url)| url.clone()).next().unwrap();
        let stack = Stack::start(datastores).await;
        let target = stack.smoke_target(String::new());
        let people = push_smoke::create_verified_accounts(&target, 2)
            .await
            .unwrap();
        let folder = std::env::temp_dir().join(format!("push-sessions-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&folder).unwrap();
        let home = Self {
            owner: Person::sign_in(&stack, &people[0]).await,
            stranger: Person::sign_in(&stack, &people[1]).await,
            stack,
            _containers: containers,
            folder,
            database_url,
        };
        home.connect().await;
        home
    }

    /// Every message so far was sent `minutes` earlier.
    async fn time_passes(&self, minutes: i32) {
        let database = sqlx::PgPool::connect(&self.database_url).await.unwrap();
        let earlier =
            "UPDATE messaging.message SET server_ts = server_ts - make_interval(mins => $1)";
        let earlier = sqlx::query(earlier).bind(minutes);
        earlier.execute(&database).await.unwrap();
        database.close().await;
    }

    /// The edits of messages that had a newer one below them already: `(edit, its message)`.
    async fn edits_above(&self, chat: ConversationId) -> Vec<(i64, i64)> {
        let database = sqlx::PgPool::connect(&self.database_url).await.unwrap();
        let edits = "SELECT edit.seq, edit.target_seq FROM messaging.message edit
            WHERE edit.conversation_id = $1 AND edit.kind = 2 AND EXISTS (
                SELECT 1 FROM messaging.message newer
                WHERE newer.conversation_id = $1 AND newer.kind = 1
                  AND newer.seq > edit.target_seq AND newer.seq < edit.seq)";
        let edits = sqlx::query_as(edits).bind(chat.0);
        let edits = edits.fetch_all(&database).await.unwrap();
        database.close().await;
        edits
    }

    fn computer(&self) -> Computer {
        Computer::new(&self.stack.auth_url, &self.folder, KeyStorage::SoftwareFile).unwrap()
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Value) -> Value {
        let url = format!("{}{path}", self.stack.auth_url);
        let request = reqwest::Client::new().request(method, url);
        let request = request.bearer_auth(&self.owner.token).json(&body);
        let answer = request.send().await.unwrap();
        assert!(answer.status().is_success(), "{path}: {}", answer.status());
        answer.json().await.unwrap_or_default()
    }

    /// The person types a code at the computer and approves it in the app.
    async fn connect(&self) {
        let code = self
            .call(reqwest::Method::POST, "/v1/computers/codes", Value::Null)
            .await;
        let computer = self.computer();
        let connecting = computer.connect_with_code("Desk", code["code"].as_str().unwrap());
        let approving = async {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let listed = self
                    .call(reqwest::Method::GET, "/v1/computers", Value::Null)
                    .await;
                let waiting = &listed["computers"][0];
                let Some(id) = waiting["computer_id"].as_str() else {
                    continue;
                };
                let path = format!("/v1/computers/{id}/approve");
                let body = json!({ "key_thumbprint": waiting["key_thumbprint"] });
                return self.call(reqwest::Method::POST, &path, body).await;
            }
        };
        let (connected, _) = tokio::join!(connecting, approving);
        connected.unwrap();
    }

    /// A program starts the bridge for the session `title`, and says what the chat missed.
    async fn attach(&self, title: &str) -> Program {
        let (ours, theirs_in) = duplex(1 << 16);
        let (mut theirs_out, ours_in) = duplex(1 << 16);
        let hello = json!({ "id": 1, "method": "attach/hello", "params": {
            "protocolVersion": 1, "sessionRef": format!("session-reference-{title}"),
            "folder": self.folder, "title": title, "permissionMode": "default",
            "gatesSessions": true,
        } });
        write_frame(&mut theirs_out, &hello).await.unwrap();
        let (computer, socket_url) = (self.computer(), Some(self.stack.socket_url.clone()));
        let bridge = tokio::spawn(async move {
            let attachment = Attachment::accept(ours_in, ours).await.unwrap();
            let computer = &computer;
            let server = Server {
                computer,
                socket_url,
                sign_in_gap: Duration::from_secs(1),
            };
            serve(&attachment, &server).await
        });
        let mut program = Program {
            frames: FrameReader::new(theirs_in),
            writer: theirs_out,
            bridge,
            tools: Value::Null,
        };
        program.tools = program.hears("attach/tools").await["params"].clone();
        let asked = program.hears("session/getHistory").await;
        program.answers(&asked, json!({ "entries": [] })).await;
        program
    }
}

/// The program that the person works in, such as Coda.
struct Program {
    frames: FrameReader<DuplexStream>,
    writer: DuplexStream,
    bridge: JoinHandle<Result<(), Refused>>,
    tools: Value,
}

impl Program {
    async fn next(&mut self, method: &str) -> Value {
        loop {
            let frame = self.frames.next().await.unwrap().expect("a frame");
            if frame["method"] == method {
                return frame;
            }
        }
    }

    /// The result of the next request that the chat answered.
    async fn next_answer(&mut self) -> Value {
        let answer = async {
            loop {
                let frame = self.frames.next().await.unwrap().expect("a frame");
                if frame.get("method").is_none() && frame.get("result").is_some() {
                    return frame["result"].clone();
                }
            }
        };
        let answer = tokio::time::timeout(WAIT, answer).await;
        answer.expect("no answer")
    }

    async fn hears(&mut self, method: &str) -> Value {
        let heard = tokio::time::timeout(WAIT, self.next(method)).await;
        heard.unwrap_or_else(|_| panic!("no {method}"))
    }

    /// The next prompt has `words`. Its turn ends at once.
    async fn is_asked(&mut self, words: &str) -> Value {
        let prompt = self.hears("session/prompt").await;
        let text = prompt["params"]["text"].as_str().unwrap();
        assert!(text.contains(words), "{text} instead of {words}");
        self.answers(&prompt, json!({ "ok": true })).await;
        prompt["params"].clone()
    }

    async fn is_asked_nothing(&mut self) {
        let asked = tokio::time::timeout(QUIET, self.next("session/prompt")).await;
        assert!(asked.is_err(), "{asked:?}");
    }

    async fn says(&mut self, message: Value) {
        write_frame(&mut self.writer, &message).await.unwrap();
    }

    async fn answers(&mut self, asked: &Value, result: Value) {
        self.says(json!({ "id": asked["id"], "result": result }))
            .await;
    }

    /// The model uses a tool; the result's `detail`.
    async fn uses(&self, tool: &str, arguments: Value) -> String {
        use_tool(&self.tools, tool, arguments).await
    }

    /// The program is asked `count` texts with the `words` and a number, in their order.
    async fn is_asked_all(&mut self, words: &str, count: usize) {
        for index in 0..count {
            self.is_asked(&format!("{words} {index}.")).await;
        }
    }

    async fn ends(self) {
        drop((self.frames, self.writer));
        let ended = tokio::time::timeout(WAIT, self.bridge).await;
        ended.unwrap().unwrap().unwrap();
    }
}

/// The model of the program with these `tools` uses one of them; the result's `detail`.
async fn use_tool(tools: &Value, tool: &str, arguments: Value) -> String {
    let env = &tools["env"];
    let endpoint = parse_endpoint(env[ENDPOINT_ENV].as_str().unwrap()).unwrap();
    let token = env[TOKEN_ENV].as_str().unwrap().to_owned();
    let (ours, theirs) = duplex(1 << 16);
    let (reader, writer) = tokio::io::split(theirs);
    let server = tokio::spawn(async move {
        let connector = Arc::new(EndpointConnector(endpoint));
        serve_tools(reader, writer, (connector, &token), &session_tools()).await
    });
    let (reader, mut writer) = tokio::io::split(ours);
    let params = json!({ "name": tool, "arguments": arguments });
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    writer
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    let read = BufReader::new(reader).read_line(&mut line).await;
    read.unwrap();
    server.abort();
    let answer: Value = serde_json::from_str(&line).unwrap();
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    let result: Value = serde_json::from_str(text).unwrap();
    assert_eq!(result["code"], "done", "{result}");
    result["detail"].as_str().unwrap().to_owned()
}

/// A model writes `count` messages in a row to `handle`, in one turn. Each one is taken.
async fn writes(tools: &Value, handle: &str, words: &str, count: usize) {
    for index in 0..count {
        let message = json!({ "to": handle, "text": format!("{words} {index}.") });
        use_tool(tools, "send_message", message).await;
    }
}

/// The handle in the line of the session `title`.
fn handle_of(list: &str, title: &str) -> String {
    let line = list
        .lines()
        .find(|line| line.contains(&format!("\"{title}\"")));
    let line = line.unwrap_or_else(|| panic!("{title} is not in {list:?}"));
    line.split(' ').next().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_find_each_other_and_lose_no_text() {
    let home = Home::new().await;
    let alpha = home.attach("Alpha").await;
    let mut beta = home.attach("Beta").await;

    // They never had a chat, and nobody else learns of them.
    let handle = handle_of(&alpha.uses("list_sessions", json!({})).await, "Beta");
    handle_of(&beta.uses("list_sessions", json!({})).await, "Alpha");
    let found = home.stranger.client.lookup(&handle).await;
    assert_eq!(
        found.map_err(|error| error.code().to_owned()).unwrap_err(),
        "user_not_found"
    );
    home.owner.client.lookup(&handle).await.unwrap();
    let to_beta = |text: &str| json!({ "to": handle, "text": text });
    alpha.uses("send_message", to_beta("which version?")).await;
    let asked = beta.is_asked("which version?").await;
    assert_eq!(asked["sender"]["isSession"], true);

    // Beta is closed, and both write to it.
    let chat = home.owner.chat("Beta").await;
    home.owner.client.send(chat, "before the end").unwrap();
    beta.is_asked("before the end").await;
    beta.ends().await;
    alpha.uses("send_message", to_beta("one while away")).await;
    home.owner.client.send(chat, "two while away").unwrap();
    home.owner.client.send(chat, "three while away").unwrap();
    alpha.uses("send_message", to_beta("four while away")).await;
    until("the texts are stored", || {
        (!home.owner.client.has_unsent().unwrap()).then_some(())
    })
    .await;
    let mut beta = home.attach("Beta").await;
    let mut heard = Vec::new();
    for _ in 0..4 {
        let prompt = beta.hears("session/prompt").await;
        beta.answers(&prompt, json!({ "ok": true })).await;
        heard.push(prompt["params"]["text"].as_str().unwrap().to_owned());
    }
    let place = |words: &str| {
        heard
            .iter()
            .position(|text| text.contains(words))
            .expect(words)
    };
    assert!(
        place("one while away") < place("four while away"),
        "{heard:?}"
    );
    assert!(
        place("two while away") < place("three while away"),
        "{heard:?}"
    );
    beta.is_asked_nothing().await;
    beta.ends().await;

    // Each came once.
    let mut beta = home.attach("Beta").await;
    beta.is_asked_nothing().await;

    // A question waits, and the person writes something else meanwhile.
    let question = json!({ "question": "Session \"Alpha\" asks: run it?", "options": ["Allow once", "Refuse"] });
    beta.says(json!({ "id": "q-1", "method": "request/question", "params": question }))
        .await;
    let card = home.owner.reads(chat, "run it?").await;
    home.owner.client.send(chat, "go on with the cart").unwrap();
    beta.is_asked("go on with the cart").await;

    // It is answered in the program, so nobody can press the card any more.
    let resolved = json!({ "id": "q-1" });
    beta.says(json!({ "method": "attach/requestResolved", "params": resolved }))
        .await;
    let is_closed = |message: &Message| {
        message.client_msg_id == card.client_msg_id
            && message
                .body
                .as_deref()
                .is_some_and(|body| body.contains("Answered in the terminal."))
    };
    until("the card closes", || {
        home.owner.messages(chat).into_iter().find(is_closed)
    })
    .await;
    beta.ends().await;
    alpha.ends().await;
}

/// Work without a person: more messages than an account may look up handles in an hour, and more
/// than other agents may write.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_write_to_each_other_as_much_as_they_work() {
    let home = Home::new().await;
    let mut alpha = home.attach("Alpha").await;
    let mut beta = home.attach("Beta").await;
    let mut gamma = home.attach("Gamma").await;
    let list = alpha.uses("list_sessions", json!({})).await;
    let (to_beta, to_gamma) = (handle_of(&list, "Beta"), handle_of(&list, "Gamma"));
    let list = beta.uses("list_sessions", json!({})).await;
    let to_alpha = handle_of(&list, "Alpha");
    let tools = [&alpha, &beta, &gamma].map(|program| program.tools.clone());

    // Three side by side, each 60 in a row.
    tokio::join!(
        writes(&tools[0], &to_beta, "alpha", 60),
        writes(&tools[1], &to_gamma, "beta", 60),
        writes(&tools[2], &to_alpha, "gamma", 60),
        beta.is_asked_all("alpha", 60),
        gamma.is_asked_all("beta", 60),
        alpha.is_asked_all("gamma", 60),
    );

    // 200 in the hour between two of them, 140 of these in 5 minutes. The limit of an account, 120
    // writes in a minute, holds for a session too.
    home.time_passes(10).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    tokio::join!(
        writes(&tools[0], &to_beta, "more", 70),
        writes(&tools[1], &to_alpha, "answer", 70),
        beta.is_asked_all("more", 70),
        alpha.is_asked_all("answer", 70),
    );
    for program in [alpha, beta, gamma] {
        program.ends().await;
    }
}

/// What the person reads in `chat`, oldest first.
fn read_texts(person: &Person, chat: ConversationId) -> Vec<String> {
    let mut messages = person.messages(chat);
    messages.sort_by_key(|message| message.seq);
    let read = |message: &Message| {
        let body = message.body.clone().unwrap_or_default();
        let rich: Option<Value> = serde_json::from_str(&body).ok();
        let text = rich.and_then(|rich| rich["params"]["text"].as_str().map(str::to_owned));
        text.unwrap_or(body)
    };
    messages.iter().map(read).collect()
}

/// The person writes while the session answers: the answer goes on below.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_goes_on_below_what_the_person_writes_meanwhile() {
    let home = Home::new().await;
    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    home.owner.client.send(chat, "look at the parser").unwrap();
    let prompt = alpha.hears("session/prompt").await;
    let event = |name: &str, params: Value| json!({ "method": name, "params": params });
    let writes = |delta: &str| event("event/assistantText", json!({ "delta": delta }));
    let begun = json!({ "turnId": "t1", "phase": "responding" });
    alpha.says(event("event/activity", begun)).await;
    alpha.says(writes("I look at the lexer. ")).await;
    home.owner.reads(chat, "the lexer.").await;
    alpha.says(writes("It is fine. ")).await;
    home.owner.reads(chat, "It is fine.").await;
    // An edit on its way may still land above the next message. Here none is.
    tokio::time::sleep(Duration::from_secs(2)).await;

    home.owner.client.send(chat, "and the tests").unwrap();
    let steer = alpha.hears("session/steer").await;
    alpha.answers(&steer, json!({ "ok": true })).await;
    for part in ["Now the tests. ", "They pass. ", "All of them."] {
        alpha.says(writes(part)).await;
        tokio::time::sleep(Duration::from_millis(2_500)).await;
    }
    let call =
        json!({ "toolName": "read_file", "callId": "c1", "inputJson": "{\"path\":\"a.rs\"}" });
    alpha.says(event("event/toolCall", call)).await;
    let result = json!({ "toolName": "read_file", "callId": "c1", "status": "Succeeded" });
    alpha.says(event("event/toolResult", result)).await;
    alpha
        .says(writes("Done: a **Vec<String>** in [a.rs](a.rs)."))
        .await;
    let limit = json!({ "kind": "max_tokens", "message": "The response was truncated." });
    alpha.says(event("event/limitReached", limit)).await;
    let ended = json!({ "turnId": "t1", "interrupted": false });
    alpha.says(event("event/turnEnded", ended)).await;
    alpha.answers(&prompt, json!({ "ok": true })).await;
    home.owner.reads(chat, "truncated").await;

    let texts = read_texts(&home.owner, chat);
    let from = texts.iter().position(|text| text == "look at the parser");
    assert_eq!(
        texts[from.expect("the first text")..],
        [
            "look at the parser",
            "I look at the lexer. It is fine. ",
            "and the tests",
            "Now the tests. They pass. All of them.",
            "1 step",
            "Done: a **Vec\\<String\\>** in a.rs (a.rs).",
            "The response was truncated.",
        ]
    );
    assert_eq!(home.edits_above(chat).await, []);
    alpha.ends().await;
}

/// The person writes while a table and then a program arrive: both go on whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_and_a_program_go_on_whole_below_what_the_person_writes() {
    let home = Home::new().await;
    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    home.owner.client.send(chat, "show me").unwrap();
    let prompt = alpha.hears("session/prompt").await;
    let event = |name: &str, params: Value| json!({ "method": name, "params": params });
    let begun = json!({ "turnId": "t1", "phase": "responding" });
    alpha.says(event("event/activity", begun)).await;
    let header = "| No | Price |\n|---|--:|\n";
    let table = [
        &format!("{header}| 1 | 3,00 |\n| 2 | 6,"),
        "00 |\n| 3 | 9,00 |\n",
    ];
    let program = ["```python\na = 1\nb = compute(", "2)\nc = 3\n```\n"];
    let mut read = Vec::new();
    for (name, [first, rest]) in [("table", table), ("program", program)] {
        let writes = |delta: &str| event("event/assistantText", json!({ "delta": delta }));
        alpha.says(writes(first)).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        home.owner.client.send(chat, name).unwrap();
        let steer = alpha.hears("session/steer").await;
        alpha.answers(&steer, json!({ "ok": true })).await;
        alpha.says(writes(rest)).await;
        alpha
            .says(event("event/assistantTextComplete", json!({})))
            .await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let texts = read_texts(&home.owner, chat);
        read.extend(texts[texts.len() - 3..].to_vec());
    }
    let ended = json!({ "turnId": "t1", "interrupted": false });
    alpha.says(event("event/turnEnded", ended)).await;
    alpha.answers(&prompt, json!({ "ok": true })).await;
    assert_eq!(
        read,
        [
            format!("{header}| 1 | 3,00 |\n"),
            "table".to_owned(),
            format!("{header}| 2 | 6,00 |\n| 3 | 9,00 |\n"),
            "```python\na = 1\n```".to_owned(),
            "program".to_owned(),
            "```python\nb = compute(2)\nc = 3\n```\n".to_owned(),
        ]
    );
    assert_eq!(home.edits_above(chat).await, []);
    alpha.ends().await;
}
