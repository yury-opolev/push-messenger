//! The Claude backend ([`crate::claude`]) against the core: its questions are open in the
//! session's terminal too.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

use super::tests::{Harness, settle};
use crate::claude::{Channel, ClaudeBackend};

/// The bridge with a session that says what a test tells it to.
struct Session {
    h: Harness,
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
}

impl Session {
    async fn started() -> Self {
        let (input, server_input) = tokio::io::duplex(1 << 16);
        let (server_output, output) = tokio::io::duplex(1 << 16);
        let channel = Channel::serve(server_input, server_output);
        let mut h = Harness::custom(|events| Arc::new(ClaudeBackend::new(channel, events, true)));
        h.start();
        settle().await;
        let mut session = Self {
            h,
            input,
            output: BufReader::new(output).lines(),
        };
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
        let line = self.output.next_line().await.unwrap().unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["params"].clone()
    }

    async fn asks(&mut self, id: &str) {
        let params = json!({ "request_id": id, "tool_name": "Bash" });
        let method = "notifications/claude/channel/permission_request";
        self.says(json!({ "method": method, "params": params }))
            .await;
    }

    async fn calls(&mut self, tool: &str, arguments: Value) {
        let params = json!({ "name": tool, "arguments": arguments });
        self.says(json!({ "id": 1, "method": "tools/call", "params": params }))
            .await;
        self.output.next_line().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_text_while_a_card_is_open_is_for_claude_and_only_yes_or_no_answers() {
    let mut session = Session::started().await;
    session.h.messenger.owner_says("build it");
    assert_eq!(session.hears().await["content"], "build it");
    session.asks("aaaaa").await;
    session.h.card(1).await;
    session.h.messenger.owner_says("and test it");
    session.h.messenger.owner_says(" Yes ");
    let answer = json!({ "request_id": "aaaaa", "behavior": "allow" });
    assert_eq!(session.hears().await, answer);

    session.calls("reply", json!({ "text": "built" })).await;
    assert_eq!(session.hears().await["content"], "and test it");
}

#[tokio::test(start_paused = true)]
async fn a_card_closes_when_the_terminal_answered_first() {
    let mut session = Session::started().await;
    session.asks("aaaaa").await;
    session.h.card(1).await;
    session
        .calls("reply", json!({ "text": "done anyway" }))
        .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    session.h.messenger.owner_says("yes");
    assert_eq!(session.hears().await["content"], "yes", "no card is open");
}
