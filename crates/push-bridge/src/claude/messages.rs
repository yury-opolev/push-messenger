//! The JSON of the channel: what the server says about itself, its tools, and the
//! notifications both ways.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::mcp::{object_schema, text_property, version_for};

/// The server's name: Claude Code shows the tool as `mcp__push__reply`.
pub const SERVER_NAME: &str = "push";
/// Claude's tool.
pub const REPLY_TOOL: &str = "reply";
/// The tool of the session's hooks: they say when Claude works and when it is done.
pub const STATE_TOOL: &str = "session_state";
/// Claude Code asks whether a tool may run.
pub const PERMISSION_REQUEST: &str = "notifications/claude/channel/permission_request";

const MESSAGE: &str = "notifications/claude/channel";
const PERMISSION_ANSWER: &str = "notifications/claude/channel/permission";

const INSTRUCTIONS: &str = "\
This channel connects the session to its owner's push-messenger chat. A message from it has \
sender=\"owner\": the bridge delivers texts of the agent's owner only. The owner reads the chat, \
not this terminal, so answer with the reply tool; nothing else you write reaches them. Send one \
reply when you are done. For news in the middle of long work, call reply with more=true. A \
message with sender=\"bridge\" is a note about the connection and needs no reply. With \
recorded=\"true\" the chat is recorded for audit.";

/// Who a pushed message is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Owner,
    /// The bridge itself, about the connection.
    Bridge,
}

/// The answer to `initialize`.
pub fn initialized(params: &Value) -> Value {
    json!({
        "protocolVersion": version_for(params),
        "capabilities": {
            "tools": {},
            "experimental": { "claude/channel": {}, "claude/channel/permission": {} },
        },
        "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

/// The answer to `tools/list`.
pub fn tools() -> Value {
    json!({ "tools": [{
        "name": REPLY_TOOL,
        "description": "Send a message to your owner in their push-messenger chat with you. \
            Markdown is shown formatted.",
        "inputSchema": object_schema(
            json!({
                "text": text_property("The message."),
                "more": {
                    "type": "boolean",
                    "description": "true: you are still working and will reply again. Leave it \
                        out for the final answer.",
                },
            }),
            &["text"],
        ),
    }, {
        "name": STATE_TOOL,
        "description": "For the hooks of this session only. Do not call it.",
        "inputSchema": object_schema(
            json!({ "state": { "type": "string", "enum": ["busy", "idle"] } }),
            &["state"],
        ),
    }] })
}

/// A message for the session.
pub fn message(text: &str, sender: Sender, recorded: bool) -> Value {
    let sender = match sender {
        Sender::Owner => "owner",
        Sender::Bridge => "bridge",
    };
    let mut meta = json!({ "sender": sender });
    if recorded {
        meta["recorded"] = json!("true");
    }
    notification(MESSAGE, json!({ "content": text, "meta": meta }))
}

/// The owner's answer to a permission question.
pub fn permission_answer(id: &str, allowed: bool) -> Value {
    let behavior = if allowed { "allow" } else { "deny" };
    notification(
        PERMISSION_ANSWER,
        json!({ "request_id": id, "behavior": behavior }),
    )
}

fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// The arguments of the reply tool.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyArguments {
    pub text: String,
    #[serde(default)]
    pub more: bool,
}

/// What a hook says about the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Busy,
    Idle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateArguments {
    state: SessionState,
}

/// What a `tools/call` asks for.
pub enum ToolCall {
    Reply(ReplyArguments),
    State(SessionState),
}

/// The tool call in `params`, or what is wrong with it.
pub fn tool_call(params: &Value) -> Result<ToolCall, String> {
    let arguments = params["arguments"].clone();
    let invalid = |error: serde_json::Error| format!("invalid arguments: {error}");
    match params["name"].as_str() {
        Some(REPLY_TOOL) => {
            let reply: ReplyArguments = serde_json::from_value(arguments).map_err(invalid)?;
            if reply.text.trim().is_empty() {
                return Err("text must not be empty".to_owned());
            }
            Ok(ToolCall::Reply(reply))
        }
        Some(STATE_TOOL) => serde_json::from_value::<StateArguments>(arguments)
            .map(|arguments| ToolCall::State(arguments.state))
            .map_err(invalid),
        _ => Err("unknown tool".to_owned()),
    }
}

/// What Claude Code says about a tool that wants to run.
#[derive(Deserialize)]
pub struct PermissionParams {
    pub request_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_preview: String,
}

impl PermissionParams {
    /// What the card shows: what the tool does, then its input.
    pub fn preview(&self) -> String {
        [self.description.trim(), self.input_preview.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_a_channel_that_relays_permissions() {
        let answer = initialized(&json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(answer["protocolVersion"], "2025-03-26");
        let experimental = &answer["capabilities"]["experimental"];
        assert_eq!(experimental["claude/channel"], json!({}));
        assert_eq!(experimental["claude/channel/permission"], json!({}));
        assert_eq!(tools()["tools"][0]["name"], REPLY_TOOL);
    }

    #[test]
    fn a_message_names_its_sender_and_says_when_it_is_recorded() {
        let plain = message("hi", Sender::Owner, false);
        assert_eq!(plain["method"], "notifications/claude/channel");
        assert_eq!(
            plain["params"],
            json!({ "content": "hi", "meta": { "sender": "owner" } })
        );
        let recorded = message("hi", Sender::Bridge, true);
        assert_eq!(
            recorded["params"]["meta"],
            json!({ "sender": "bridge", "recorded": "true" })
        );
    }

    #[test]
    fn a_permission_answer_allows_or_denies() {
        assert_eq!(
            permission_answer("abcde", true)["params"],
            json!({ "request_id": "abcde", "behavior": "allow" })
        );
        assert_eq!(
            permission_answer("abcde", false)["params"]["behavior"],
            "deny"
        );
    }

    #[test]
    fn a_reply_needs_its_text() {
        let call = |arguments: Value| json!({ "name": "reply", "arguments": arguments });
        let Ok(ToolCall::Reply(good)) = tool_call(&call(json!({ "text": "hi" }))) else {
            panic!("not a reply");
        };
        assert_eq!((good.text.as_str(), good.more), ("hi", false));
        for bad in [
            call(json!({})),
            call(json!({ "text": "  " })),
            call(json!({ "text": "hi", "to": "bob" })),
            json!({ "name": "other", "arguments": { "text": "hi" } }),
            json!({ "name": "session_state", "arguments": { "state": "asleep" } }),
        ] {
            assert!(tool_call(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_hook_says_busy_or_idle() {
        for (word, state) in [("busy", SessionState::Busy), ("idle", SessionState::Idle)] {
            let call = json!({ "name": "session_state", "arguments": { "state": word } });
            assert!(matches!(tool_call(&call), Ok(ToolCall::State(said)) if said == state));
        }
    }

    #[test]
    fn a_preview_leaves_out_what_is_empty() {
        let question = |description: &str| PermissionParams {
            request_id: "abcde".into(),
            tool_name: "Bash".into(),
            description: description.into(),
            input_preview: "{\"command\":\"ls\"}".into(),
        };
        assert_eq!(question(" ").preview(), "{\"command\":\"ls\"}");
        assert_eq!(
            question("List files").preview(),
            "List files\n\n{\"command\":\"ls\"}"
        );
    }
}
