use tokio::io::{AsyncBufReadExt, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio::time::Instant;

use super::*;

/// Claude Code's side of a channel.
struct Session {
    channel: Channel,
    input: Option<WriteHalf<DuplexStream>>,
    output: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl Session {
    /// A session that has only started the server.
    fn starting() -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (server_input, server_output) = tokio::io::split(theirs);
        let (output, input) = tokio::io::split(ours);
        Self {
            channel: Channel::serve(server_input, server_output),
            input: Some(input),
            output: BufReader::new(output).lines(),
        }
    }

    async fn connected() -> Self {
        let mut session = Self::starting();
        session
            .says(json!({ "method": "notifications/initialized" }))
            .await;
        session
    }

    async fn says(&mut self, message: Value) {
        let line = format!("{message}\n");
        let input = self.input.as_mut().unwrap();
        input.write_all(line.as_bytes()).await.unwrap();
    }

    async fn hears(&mut self) -> Value {
        let line = self.output.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// The answer to a request.
    async fn asks(&mut self, method: &str, params: Value) -> Value {
        self.says(json!({ "id": 7, "method": method, "params": params }))
            .await;
        let answer = self.hears().await;
        assert_eq!(answer["id"], 7);
        answer
    }

    async fn calls(&mut self, tool: &str, arguments: Value) -> Value {
        self.asks(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
        .await["result"]
            .clone()
    }

    async fn hook(&mut self, state: &str) {
        let answer = self.calls("session_state", json!({ "state": state })).await;
        assert_eq!(answer, json!({ "content": [] }));
    }
}

/// How long `future` takes, in whole seconds.
async fn seconds(future: impl Future<Output = ()>) -> u64 {
    let start = Instant::now();
    future.await;
    start.elapsed().as_secs()
}

#[tokio::test]
async fn it_answers_as_an_mcp_server_before_the_bridge_is_connected() {
    let mut session = Session::starting();
    let params = json!({ "protocolVersion": "2025-06-18", "clientInfo": { "version": "2.1.0" } });
    let answer = session.asks("initialize", params).await;
    assert_eq!(answer["result"]["serverInfo"]["name"], "push");
    assert_eq!(session.channel.version().as_deref(), Some("2.1.0"));
    assert_eq!(session.asks("ping", json!({})).await["result"], json!({}));
    let tools = session.asks("tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"][0]["name"], "reply");
    let unknown = session.asks("server/discover", json!({})).await;
    assert_eq!(unknown["error"]["code"], METHOD_NOT_FOUND);
    let early = session.calls("reply", json!({ "text": "hi" })).await;
    assert_eq!(early["isError"], true);
    assert_eq!(early["content"][0]["text"], NOT_CONNECTED);
    let wrong = session.asks("tools/call", json!({ "name": "other" })).await;
    assert_eq!(wrong["error"]["code"], INVALID_PARAMS);
}

#[tokio::test]
async fn replies_and_questions_reach_the_listener() {
    let mut session = Session::connected().await;
    let mut listener = session.channel.listen();
    let sent = session
        .calls("reply", json!({ "text": "hi", "more": true }))
        .await;
    assert_eq!(sent["isError"], false);
    let reply = FromClaude::Reply {
        text: "hi".into(),
        more: true,
    };
    assert_eq!(listener.recv().await, Some(reply));

    let method = "notifications/claude/channel/permission_request";
    session
        .says(json!({ "method": method, "params": {} }))
        .await;
    let params = json!({ "request_id": "abcde", "tool_name": "Write", "input_preview": "x" });
    session
        .says(json!({ "method": method, "params": params }))
        .await;
    let question = PermissionQuestion {
        id: "abcde".into(),
        tool: "Write".into(),
        preview: "x".into(),
        is_cut: false,
    };
    assert_eq!(
        listener.recv().await,
        Some(FromClaude::Permission(question)),
        "the unreadable one is left out"
    );
    session.channel.answer_permission("abcde", true);
    assert_eq!(session.hears().await["params"]["behavior"], "allow");
}

#[tokio::test(start_paused = true)]
async fn it_is_idle_only_after_the_session_is_connected() {
    let mut session = Session::starting();
    let idle = session.channel.clone();
    let mut waiting = tokio::spawn(async move { idle.idle().await });
    let early = tokio::time::timeout(Duration::from_secs(60), &mut waiting).await;
    assert!(early.is_err());
    session
        .says(json!({ "method": "notifications/initialized" }))
        .await;
    waiting.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn hooks_say_when_claude_is_idle() {
    let mut session = Session::connected().await;
    let _listener = session.channel.listen();
    session.channel.idle().await;
    session.hook("busy").await;
    session.calls("reply", json!({ "text": "done" })).await;
    let idle = session.channel.idle();
    let early = tokio::time::timeout(Duration::from_secs(600), idle).await;
    assert!(early.is_err(), "with hooks a reply is not the end");
    session.channel.set_idle();
    assert_eq!(seconds(session.channel.idle()).await, 1);
}

#[tokio::test(start_paused = true)]
async fn an_idle_hook_goes_to_the_listener_or_counts_at_once() {
    let mut session = Session::connected().await;
    session.hook("busy").await;
    session.hook("idle").await;
    session.channel.idle().await;

    let mut listener = session.channel.listen();
    session.hook("busy").await;
    session.hook("idle").await;
    assert_eq!(listener.recv().await, Some(FromClaude::Idle { text: None }));
    let idle = session.channel.idle();
    assert!(
        tokio::time::timeout(Duration::from_secs(60), idle)
            .await
            .is_err(),
        "the listener ends its turn first"
    );
}

#[tokio::test(start_paused = true)]
async fn without_hooks_the_final_reply_makes_it_idle_a_little_later() {
    let mut session = Session::connected().await;
    let _listener = session.channel.listen();
    session.channel.idle().await;
    session.channel.push_owner_text("work", false);
    assert_eq!(session.hears().await["params"]["content"], "work");
    session
        .calls("reply", json!({ "text": "still", "more": true }))
        .await;
    let idle = session.channel.idle();
    let early = tokio::time::timeout(Duration::from_secs(600), idle).await;
    assert!(early.is_err(), "more follows");
    session.calls("reply", json!({ "text": "done" })).await;
    assert_eq!(seconds(session.channel.idle()).await, 11);
}

#[tokio::test(start_paused = true)]
async fn a_failure_is_told_once_and_then_with_each_reply() {
    let mut session = Session::connected().await;
    session.channel.fail("no key").await;
    let note = session.hears().await;
    assert_eq!(note["params"]["meta"]["sender"], "bridge");
    let text = "push-messenger is not connected: no key";
    assert_eq!(note["params"]["content"], text);
    let reply = session.calls("reply", json!({ "text": "hi" })).await;
    assert_eq!(reply["isError"], true);
    assert_eq!(reply["content"][0]["text"], text);
}

#[tokio::test]
async fn the_end_of_the_input_ends_the_session() {
    let mut session = Session::starting();
    session.input = None;
    drop(session.output);
    session.channel.closed().await;
    session.channel.fail("too late").await;
    session.channel.set_idle();
    session.channel.push_owner_text("too late", false);
    session.channel.closed().await;
}

#[tokio::test]
async fn a_line_that_is_too_long_ends_the_session() {
    let mut session = Session::starting();
    let mut input = session.input.take().unwrap();
    let flood = vec![b'x'; MAX_INPUT + 2];
    let _ = input.write_all(&flood).await;
    session.channel.closed().await;
}
