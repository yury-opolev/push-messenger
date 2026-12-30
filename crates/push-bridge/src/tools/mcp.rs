//! `push-agent-bridge tools-mcp`: a small stdio MCP server (newline-delimited JSON-RPC
//! 2.0) that Coda starts from the `.mcp.json` the Coda backend writes. It offers the
//! bridge's actions as tools and forwards each call over the tools endpoint
//! ([`super::ENDPOINT_ENV`]) with the run's token ([`super::TOKEN_ENV`]); the result is
//! the tool's text (the [`ActionResult`] as JSON), an error for every code but `done`,
//! `queued` and `waiting_for_owner`.

use std::io;
use std::sync::Arc;

use push_bridge_control::Endpoint;
use push_bridge_control::MAX_LINE;
use push_bridge_control::transport::{Stream, connect_same_user};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::schema::{session_tools, tools};
use super::{
    ENDPOINT_ENV, Line, Refusal, Reply, SESSION_ENV, TOKEN_ENV, next_line, parse_endpoint,
};
use crate::actions::{Action, ActionCode, ActionResult};

/// The MCP versions this server speaks; it answers a client's version it knows with that
/// version, any other with the latest.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
/// The latest of [`PROTOCOL_VERSIONS`].
pub const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
/// The server's name: Coda shows the tools as `mcp__push_<tool>`.
pub const SERVER_NAME: &str = "push";

/// The longest line read from the client.
pub(crate) const MAX_INPUT: usize = 4 << 20;
pub(crate) const PARSE_ERROR: i64 = -32700;
pub(crate) const INVALID_PARAMS: i64 = -32602;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;

/// What the model is told about the tools' results.
const INSTRUCTIONS: &str = "\
These tools act on push-messenger for your owner: messages, images, contact requests, groups \
and calls. Each returns JSON {code, detail, ...}. code \"done\": carried out; a message has \
reached the server. \"queued\": the server has not confirmed it yet; do not send it again. \
\"waiting_for_owner\": your owner decides; the bridge finishes it once approved (do not \
retry; \"outgoing\" lists what waits). Errors: \"not_allowed_by_owner\" (your owner turned \
it off), \"rate_limited\" (not carried out and not queued: try again after retry_after_s \
seconds, not before; if it is not needed, end your turn). A long message goes in parts: when the detail says \
that not all of it was sent, do not send the whole message again, only what is missing. \
Other errors: \"not_found\", \"not_contact\" (send request_contact \
first; if you are contacts already, the chat is closed: do not try again), \
\"contact_unavailable\" (this person can't be contacted: do not try again), \
\"contact_requests_paused\" (too many of your contact requests were refused: send none to \
anybody before retry_after_s seconds), \"not_allowed\", \"unavailable\", \"failed\".";

/// How a tool call reaches the bridge.
#[async_trait::async_trait]
pub trait Connector: Send + Sync {
    async fn connect(&self) -> io::Result<Stream>;
}

/// The tools endpoint, over the same-user transport.
pub struct EndpointConnector(pub Endpoint);

#[async_trait::async_trait]
impl Connector for EndpointConnector {
    async fn connect(&self) -> io::Result<Stream> {
        connect_same_user(&self.0).await
    }
}

/// No endpoint was given: every call fails, saying so.
struct NoEndpoint;

#[async_trait::async_trait]
impl Connector for NoEndpoint {
    async fn connect(&self) -> io::Result<Stream> {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{ENDPOINT_ENV} is not set"),
        ))
    }
}

/// Serves stdin and stdout with the endpoint and token from the environment.
pub async fn run_stdio() -> io::Result<()> {
    let connector: Arc<dyn Connector> = match std::env::var(ENDPOINT_ENV)
        .ok()
        .as_deref()
        .and_then(parse_endpoint)
    {
        Some(endpoint) => Arc::new(EndpointConnector(endpoint)),
        None => Arc::new(NoEndpoint),
    };
    let token = std::env::var(TOKEN_ENV).unwrap_or_default();
    let offered = match std::env::var_os(SESSION_ENV) {
        Some(_) => session_tools(),
        None => tools(),
    };
    let (input, output) = (tokio::io::stdin(), tokio::io::stdout());
    serve_tools(input, output, (connector, &token), &offered).await
}

/// [`serve_tools`] with the tools of an ordinary agent.
pub async fn serve<R, W>(
    input: R,
    output: W,
    connector: Arc<dyn Connector>,
    token: &str,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Send + Unpin + 'static,
{
    serve_tools(input, output, (connector, token), &tools()).await
}

/// Serves one MCP client on `input` and `output` until `input` ends, with the tools
/// `offered`; tool calls run concurrently, their answers in the order they finish.
pub async fn serve_tools<R, W>(
    input: R,
    output: W,
    (connector, token): (Arc<dyn Connector>, &str),
    offered: &[Value],
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let (lines, outgoing) = mpsc::unbounded_channel::<Value>();
    let writing = tokio::spawn(write_all(output, outgoing));
    let mut client = Client {
        connector,
        token: Arc::from(token),
        offered,
        lines,
        calls: JoinSet::new(),
    };
    let read = client.read(input).await;
    while client.calls.join_next().await.is_some() {}
    drop(client);
    let _ = writing.await;
    read
}

async fn write_all<W: AsyncWrite + Unpin>(
    mut output: W,
    mut outgoing: mpsc::UnboundedReceiver<Value>,
) {
    while let Some(message) = outgoing.recv().await {
        let mut line = message.to_string();
        line.push('\n');
        if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
            return;
        }
    }
}

/// One MCP client: what it may use, and its calls that run.
struct Client<'a> {
    connector: Arc<dyn Connector>,
    token: Arc<str>,
    offered: &'a [Value],
    lines: mpsc::UnboundedSender<Value>,
    calls: JoinSet<()>,
}

impl Client<'_> {
    fn say(&self, message: Value) {
        let _ = self.lines.send(message);
    }

    /// Answers each line until the input ends.
    async fn read<R: AsyncRead + Unpin>(&mut self, input: R) -> io::Result<()> {
        let mut reader = BufReader::new(input);
        loop {
            let text = match next_line(&mut reader, MAX_INPUT).await? {
                Some(Line::Text(text)) => text,
                Some(Line::TooLong) => {
                    self.say(error(Value::Null, PARSE_ERROR, "the line is too long"));
                    return Ok(());
                }
                None => return Ok(()),
            };
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                self.say(error(Value::Null, PARSE_ERROR, "not JSON"));
                continue;
            };
            // Notifications (no id) and the client's responses (no method) need no answer.
            if let (Some(method), Some(id)) = (
                message.get("method").and_then(Value::as_str),
                message.get("id").cloned(),
            ) {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                self.answer(id, method, &params);
            }
        }
    }

    fn answer(&mut self, id: Value, method: &str, params: &Value) {
        match method {
            "initialize" => self.say(result(id, initialize(params))),
            "ping" => self.say(result(id, json!({}))),
            "tools/list" => self.say(result(id, json!({ "tools": self.offered }))),
            "tools/call" => self.call(id, params),
            other => {
                let message = format!("method not found: {other}");
                self.say(error(id, METHOD_NOT_FOUND, &message));
            }
        }
    }

    fn call(&mut self, id: Value, params: &Value) {
        let action = match tool_action(params, self.offered) {
            Err(message) => return self.say(error(id, INVALID_PARAMS, &message)),
            Ok(Err(message)) => return self.say(result(id, tool_text(&message, true))),
            Ok(Ok(action)) => action,
        };
        let (connector, token) = (Arc::clone(&self.connector), Arc::clone(&self.token));
        let lines = self.lines.clone();
        self.calls.spawn(async move {
            let answer = forward(connector.as_ref(), &token, &action).await;
            let _ = lines.send(result(id, answer));
        });
    }
}

pub(crate) fn result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub(crate) fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// The MCP version to answer an `initialize` with.
pub(crate) fn version_for(params: &Value) -> &str {
    params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|asked| PROTOCOL_VERSIONS.contains(asked))
        .unwrap_or(LATEST_PROTOCOL_VERSION)
}

fn initialize(params: &Value) -> Value {
    json!({
        "protocolVersion": version_for(params),
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

/// The action a `tools/call` asks for: `Err` for a protocol error (no such tool),
/// `Ok(Err)` for arguments that do not fit (a tool error the model can correct).
pub(crate) fn tool_action(
    params: &Value,
    offered: &[Value],
) -> Result<Result<Action, String>, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("tools/call needs a tool name")?;
    if !offered.iter().any(|tool| tool["name"] == name) {
        return Err(format!("unknown tool: {name}"));
    }
    let mut arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return Err("the arguments must be an object".to_owned()),
    };
    arguments.insert("action".to_owned(), json!(name));
    Ok(serde_json::from_value(Value::Object(arguments))
        .map_err(|failure| format!("invalid arguments for {name}: {failure}")))
}

pub(crate) fn tool_text(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// Runs `action` on the bridge; the tool's result.
async fn forward(connector: &dyn Connector, token: &str, action: &Action) -> Value {
    match ask(connector, token, action).await {
        Ok(Reply::Result(result)) => tool_result(&result),
        Ok(Reply::Error(Refusal::Unauthorized)) => tool_text(
            "The push bridge refused this tool's token (unauthorized): Coda was started by \
             another run of the bridge.",
            true,
        ),
        Ok(Reply::Error(Refusal::Invalid)) => tool_text(
            "The push bridge did not accept the request (invalid).",
            true,
        ),
        Err(failure) => tool_text(
            &format!(
                "The push bridge cannot be reached ({failure}); these tools work only while \
                 the bridge runs."
            ),
            true,
        ),
    }
}

pub(crate) fn tool_result(result: &ActionResult) -> Value {
    let text = serde_json::to_string(result).expect("a result serializes");
    let ok = matches!(
        result.code,
        ActionCode::Done | ActionCode::Queued | ActionCode::WaitingForOwner
    );
    tool_text(&text, !ok)
}

async fn ask(connector: &dyn Connector, token: &str, action: &Action) -> io::Result<Reply> {
    let stream = connector.connect().await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut line = json!({ "token": token, "action": action }).to_string();
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    let mut reader = BufReader::new(reader);
    match next_line(&mut reader, MAX_LINE).await? {
        Some(Line::Text(text)) => serde_json::from_str(&text)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "an unreadable answer")),
        _ => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the connection closed without an answer",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, DuplexStream, Lines, ReadHalf, WriteHalf};

    use super::*;
    use crate::actions::Target;

    const WAIT: Duration = Duration::from_secs(5);

    /// A fake endpoint: records each request line and answers with the next scripted
    /// reply; with none left, refuses connections.
    #[derive(Default)]
    struct FakeEndpoint {
        replies: Mutex<Vec<Value>>,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    #[async_trait::async_trait]
    impl Connector for FakeEndpoint {
        async fn connect(&self) -> io::Result<Stream> {
            let Some(reply) = self.replies.lock().unwrap().pop() else {
                return Err(io::Error::new(io::ErrorKind::NotFound, "nobody listens"));
            };
            let (client, server) = tokio::io::duplex(1 << 16);
            let seen = Arc::clone(&self.seen);
            tokio::spawn(async move {
                let (reader, mut writer) = tokio::io::split(server);
                let mut lines = BufReader::new(reader).lines();
                if let Ok(Some(line)) = lines.next_line().await {
                    seen.lock()
                        .unwrap()
                        .push(serde_json::from_str(&line).unwrap());
                    let mut line = reply.to_string();
                    line.push('\n');
                    let _ = writer.write_all(line.as_bytes()).await;
                }
            });
            Ok(Box::new(client))
        }
    }

    struct Client {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
        next_id: u64,
    }

    impl Client {
        fn start(endpoint: Arc<FakeEndpoint>) -> Self {
            let (client, server) = tokio::io::duplex(1 << 16);
            let (input, output) = tokio::io::split(server);
            tokio::spawn(async move { serve(input, output, endpoint, "tok-1").await });
            let (reader, writer) = tokio::io::split(client);
            Self {
                lines: BufReader::new(reader).lines(),
                writer,
                next_id: 0,
            }
        }

        async fn send(&mut self, message: Value) {
            let mut line = message.to_string();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let line = tokio::time::timeout(WAIT, self.lines.next_line())
                .await
                .expect("timed out")
                .unwrap()
                .expect("a line");
            serde_json::from_str(&line).unwrap()
        }

        /// Sends a request; its response.
        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await;
            let response = self.next().await;
            assert_eq!(response["id"], id, "{response}");
            response
        }

        async fn call(&mut self, name: &str, arguments: Value) -> Value {
            self.request("tools/call", json!({"name": name, "arguments": arguments}))
                .await
        }
    }

    fn endpoint(replies: &[Value]) -> Arc<FakeEndpoint> {
        let endpoint = FakeEndpoint::default();
        *endpoint.replies.lock().unwrap() = replies.iter().rev().cloned().collect();
        Arc::new(endpoint)
    }

    #[tokio::test]
    async fn initialize_offers_tools_and_names_the_server() {
        let mut client = Client::start(endpoint(&[]));
        let response = client
            .request(
                "initialize",
                json!({"protocolVersion": "2025-03-26", "capabilities": {},
                       "clientInfo": {"name": "coda", "version": "1"}}),
            )
            .await;
        let result = &response["result"];
        assert_eq!(result["protocolVersion"], "2025-03-26");
        assert_eq!(result["capabilities"], json!({"tools": {}}));
        assert_eq!(result["serverInfo"]["name"], "push");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        client
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        let response = client
            .request("initialize", json!({"protocolVersion": "1999-01-01"}))
            .await;
        assert_eq!(
            response["result"]["protocolVersion"],
            LATEST_PROTOCOL_VERSION
        );
        assert_eq!(client.request("ping", json!({})).await["result"], json!({}));
    }

    #[tokio::test]
    async fn the_instructions_say_what_a_refused_and_a_queued_message_mean() {
        let mut client = Client::start(endpoint(&[]));
        let response = client.request("initialize", json!({})).await;
        let instructions = response["result"]["instructions"].as_str().unwrap();
        for part in [
            "\"queued\": the server has not confirmed it yet; do not send it again",
            "\"rate_limited\" (not carried out and not queued: try again after retry_after_s \
             seconds, not before; if it is not needed, end your turn)",
            "do not send the whole message again, only what is missing",
        ] {
            assert!(instructions.contains(part), "{instructions}");
        }
    }

    #[test]
    fn a_queued_message_is_no_tool_error() {
        let queued: ActionResult =
            serde_json::from_value(json!({ "code": "queued", "detail": "d" })).unwrap();
        assert_eq!(tool_result(&queued)["isError"], false);
    }

    #[tokio::test]
    async fn the_instructions_say_a_closed_chat_is_final() {
        let mut client = Client::start(endpoint(&[]));
        let response = client
            .request("initialize", json!({"protocolVersion": "2025-03-26"}))
            .await;
        let instructions = response["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains(
                "\"not_contact\" (send request_contact first; if you are contacts already, \
                 the chat is closed: do not try again)"
            ),
            "{instructions}"
        );
        for refused in [
            "\"contact_unavailable\" (this person can't be contacted: do not try again)",
            "\"contact_requests_paused\" (too many of your contact requests were refused: send none",
        ] {
            assert!(instructions.contains(refused), "{instructions}");
        }
    }

    #[tokio::test]
    async fn a_session_gets_its_own_tools_and_no_other_is_called() {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (input, output) = tokio::io::split(server);
        tokio::spawn(async move {
            serve_tools(input, output, (endpoint(&[]), "tok-1"), &session_tools()).await
        });
        let (reader, writer) = tokio::io::split(client);
        let mut client = Client {
            lines: BufReader::new(reader).lines(),
            writer,
            next_id: 0,
        };
        let listed = client.request("tools/list", Value::Null).await;
        let tools = listed["result"]["tools"].as_array().unwrap().clone();
        let names: Vec<_> = tools.iter().map(|tool| tool["name"].clone()).collect();
        let expected = [
            "send_message",
            "list_sessions",
            "notify_owner",
            "send_image",
            "send_file",
        ];
        assert_eq!(names, expected);
        let refused = client.call("create_group", json!({})).await;
        assert_eq!(refused["error"]["code"], INVALID_PARAMS);
    }

    #[tokio::test]
    async fn tools_list_has_the_nine_actions_with_schemas() {
        let mut client = Client::start(endpoint(&[]));
        let response = client.request("tools/list", Value::Null).await;
        let tools = response["result"]["tools"].as_array().unwrap().clone();
        let names: Vec<_> = tools.iter().map(|tool| tool["name"].clone()).collect();
        assert_eq!(
            names,
            [
                "request_contact",
                "send_message",
                "notify_owner",
                "create_group",
                "invite",
                "call",
                "outgoing",
                "send_image",
                "send_file"
            ]
        );
        for tool in &tools {
            assert!(!tool["description"].as_str().unwrap().is_empty());
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["to", "text"]));
        assert_eq!(
            tools[3]["inputSchema"]["properties"]["members"]["type"],
            "array"
        );
        assert_eq!(tools[5]["inputSchema"]["required"], json!(["to"]));
        let file = &tools[8];
        assert_eq!(file["inputSchema"]["required"], json!(["path"]));
        let properties = file["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(
            properties.keys().collect::<Vec<_>>(),
            ["caption", "path", "to"]
        );
        let image = &tools[7];
        assert_eq!(image["inputSchema"]["required"], json!(["path"]));
        assert_eq!(image["inputSchema"]["properties"]["path"]["type"], "string");
        assert_eq!(
            image["inputSchema"]["properties"]["caption"]["type"],
            "string"
        );
        let description = image["description"].as_str().unwrap();
        for words in [
            "PNG",
            "JPEG",
            "WebP",
            "GIF",
            "allowed roots",
            "10 MiB",
            "owner",
        ] {
            assert!(description.contains(words), "{description}");
        }
    }

    #[tokio::test]
    async fn send_image_forwards_its_path_and_caption() {
        let fake = endpoint(&[json!({"result": {"code": "done", "detail": "sent"}})]);
        let mut client = Client::start(Arc::clone(&fake));
        let response = client
            .call(
                "send_image",
                json!({"path": "out/chart.png", "caption": "the chart"}),
            )
            .await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        let seen = fake.seen.lock().unwrap().clone();
        let action: Action = serde_json::from_value(seen[0]["action"].clone()).unwrap();
        assert_eq!(
            action,
            Action::SendImage {
                path: "out/chart.png".into(),
                caption: Some("the chart".into())
            }
        );
    }

    #[tokio::test]
    async fn send_file_forwards_its_path_caption_and_addressee_and_defaults_to_the_owner() {
        let done = json!({"result": {"code": "done", "detail": "sent"}});
        let fake = endpoint(&[done.clone(), done]);
        let mut client = Client::start(Arc::clone(&fake));
        let args = json!({"path": "out/log.txt", "caption": "logs", "to": "@bob"});
        let response = client.call("send_file", args).await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        client.call("send_file", json!({"path": "a.zip"})).await;
        let seen = fake.seen.lock().unwrap().clone();
        let actions: Vec<Action> = (seen.iter())
            .map(|line| serde_json::from_value(line["action"].clone()).unwrap())
            .collect();
        assert_eq!(
            actions,
            [
                Action::SendFile {
                    path: "out/log.txt".into(),
                    caption: Some("logs".into()),
                    to: Target::Handle("bob".into()),
                },
                Action::SendFile {
                    path: "a.zip".into(),
                    caption: None,
                    to: Target::Owner,
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_call_forwards_the_action_with_the_token_and_returns_the_result() {
        let fake = endpoint(&[json!({"result": {"code": "done", "detail": "sent",
                                                "conversation": "c-1"}})]);
        let mut client = Client::start(Arc::clone(&fake));
        let response = client
            .call("send_message", json!({"to": "@bob", "text": "hi there"}))
            .await;
        let seen = fake.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [json!({"token": "tok-1",
                    "action": {"action": "send_message", "to": "@bob", "text": "hi there"}})]
        );
        let result = &response["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"][0]["type"], "text");
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            text,
            json!({"code": "done", "detail": "sent", "conversation": "c-1"})
        );
        let parsed: Action = serde_json::from_value(seen[0]["action"].clone()).unwrap();
        assert_eq!(
            parsed,
            Action::SendMessage {
                to: Target::Handle("bob".into()),
                text: "hi there".into()
            }
        );
    }

    #[tokio::test]
    async fn only_done_and_waiting_for_owner_are_no_errors() {
        let fake = endpoint(&[
            json!({"result": {"code": "waiting_for_owner", "detail": "w", "action_id": "a-1"}}),
            json!({"result": {"code": "not_allowed_by_owner", "detail": "n"}}),
            json!({"result": {"code": "unavailable", "detail": "p"}}),
            json!({"error": "unauthorized"}),
        ]);
        let mut client = Client::start(fake);
        let waiting = client.call("call", json!({"to": "owner"})).await;
        assert_eq!(waiting["result"]["isError"], false);
        assert!(
            waiting["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"action_id\":\"a-1\"")
        );
        for _ in 0..2 {
            let refused = client.call("outgoing", json!({})).await;
            assert_eq!(refused["result"]["isError"], true, "{refused}");
        }
        let unauthorized = client.call("notify_owner", json!({"text": "x"})).await;
        assert_eq!(unauthorized["result"]["isError"], true);
        assert!(
            unauthorized["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("unauthorized")
        );
    }

    #[tokio::test]
    async fn a_call_reaches_the_bridge_over_the_real_endpoint() {
        use crate::backend::BackendEvent;
        use crate::tools::endpoint::{ActionSink, ToolsServer};
        let id = format!("tm-{}", &crate::tools::new_token()[..12]);
        #[cfg(unix)]
        let root = crate::test_dir::TestDir::new();
        #[cfg(unix)]
        let endpoint = push_bridge_control::endpoint_for(&id, Some(root.path().as_os_str()));
        #[cfg(windows)]
        let endpoint = push_bridge_control::endpoint_for(&id, None);
        let endpoint = endpoint.unwrap();
        let listener = push_bridge_control::transport::Listener::bind(&endpoint).unwrap();
        let sink = ActionSink::new();
        let (events, mut actions) = mpsc::unbounded_channel();
        sink.attach(events);
        let serving = ToolsServer::new("tok-1", sink).serve(listener);
        let core = tokio::spawn(async move {
            let Some(BackendEvent::Action(request)) = actions.recv().await else {
                panic!("no action");
            };
            let _ = request.reply.send(ActionResult::done("noted"));
            request.action
        });

        let (client, server) = tokio::io::duplex(1 << 16);
        let (input, output) = tokio::io::split(server);
        let connector = Arc::new(EndpointConnector(endpoint));
        tokio::spawn(async move { serve(input, output, connector, "tok-1").await });
        let (reader, writer) = tokio::io::split(client);
        let mut client = Client {
            lines: BufReader::new(reader).lines(),
            writer,
            next_id: 0,
        };
        let response = client
            .call("notify_owner", json!({"text": "build green"}))
            .await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_eq!(
            tokio::time::timeout(WAIT, core).await.unwrap().unwrap(),
            Action::NotifyOwner {
                text: "build green".into()
            }
        );
        serving.abort();
    }

    #[tokio::test]
    async fn an_unreachable_bridge_is_a_tool_error_that_says_so() {
        let mut client = Client::start(endpoint(&[]));
        let response = client
            .call("request_contact", json!({"handle": "@al"}))
            .await;
        assert_eq!(response["result"]["isError"], true);
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("cannot be reached"), "{text}");
    }

    #[tokio::test]
    async fn unknown_tools_bad_arguments_and_methods_are_errors() {
        let fake = endpoint(&[]);
        let mut client = Client::start(Arc::clone(&fake));
        let unknown = client.call("fly", json!({})).await;
        assert_eq!(unknown["error"]["code"], INVALID_PARAMS);
        let missing = client.call("send_message", json!({"to": "@bob"})).await;
        assert_eq!(missing["result"]["isError"], true);
        assert!(
            missing["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("invalid arguments")
        );
        let method = client.request("resources/list", json!({})).await;
        assert_eq!(method["error"]["code"], METHOD_NOT_FOUND);
        client.send(json!("not a request")).await;
        client.writer.write_all(b"not json\n").await.unwrap();
        assert_eq!(client.next().await["error"]["code"], PARSE_ERROR);
        assert!(fake.seen.lock().unwrap().is_empty(), "nothing forwarded");
    }

    #[tokio::test]
    async fn a_protocol_error_names_a_missing_tool_and_arguments_that_are_no_object() {
        let mut client = Client::start(endpoint(&[]));
        let nameless = client.request("tools/call", json!({})).await;
        assert_eq!(nameless["error"]["code"], INVALID_PARAMS);
        let params = json!({"name": "outgoing", "arguments": "text"});
        let text = client.request("tools/call", params).await;
        let message = text["error"]["message"].as_str().unwrap();
        assert!(message.contains("must be an object"), "{message}");
    }

    #[tokio::test]
    async fn a_call_without_arguments_runs_and_the_bridge_refusals_are_tool_errors() {
        let refusals = [
            (json!({"error": "unauthorized"}), "unauthorized"),
            (json!({"error": "invalid"}), "did not accept"),
        ];
        for (reply, expected) in refusals {
            let mut client = Client::start(endpoint(&[reply]));
            let params = json!({"name": "outgoing", "arguments": null});
            let response = client.request("tools/call", params).await;
            assert_eq!(response["result"]["isError"], true);
            let text = response["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected), "{text}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_answer_or_none_is_a_tool_error() {
        struct Silent(&'static [u8]);

        #[async_trait::async_trait]
        impl Connector for Silent {
            async fn connect(&self) -> io::Result<Stream> {
                let (client, mut server) = tokio::io::duplex(1 << 10);
                let answer = self.0;
                tokio::spawn(async move {
                    let mut line = String::new();
                    let _ = BufReader::new(&mut server).read_line(&mut line).await;
                    let _ = server.write_all(answer).await;
                });
                Ok(Box::new(client))
            }
        }

        for (answer, expected) in [(&b"{\n"[..], "unreadable"), (&b""[..], "without an answer")] {
            let action = Action::Outgoing;
            let result = forward(&Silent(answer), "tok", &action).await;
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected), "{text}");
        }
    }

    #[tokio::test]
    async fn without_an_endpoint_every_call_fails_saying_so() {
        let failure = NoEndpoint.connect().await.err().expect("a failure");
        assert!(failure.to_string().contains(ENDPOINT_ENV));
    }

    #[tokio::test]
    async fn serving_ends_when_the_input_ends_or_a_line_is_too_long() {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (input, output) = tokio::io::split(server);
        let serving = tokio::spawn(serve(input, output, endpoint(&[]), "tok"));
        drop(client);
        assert!(serving.await.unwrap().is_ok());

        let (client, server) = tokio::io::duplex(1 << 16);
        let (input, output) = tokio::io::split(server);
        let serving = tokio::spawn(serve(input, output, endpoint(&[]), "tok"));
        let (reader, mut writer) = tokio::io::split(client);
        let long = vec![b'x'; MAX_INPUT + 1];
        let sending = tokio::spawn(async move {
            let _ = writer.write_all(&long).await;
        });
        let mut lines = BufReader::new(reader).lines();
        let line = tokio::time::timeout(WAIT, lines.next_line()).await;
        let answer: Value = serde_json::from_str(&line.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(answer["error"]["code"], PARSE_ERROR);
        assert!(serving.await.unwrap().is_ok());
        sending.abort();
    }
}
