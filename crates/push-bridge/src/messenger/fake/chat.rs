//! The chat as the server of the test messenger has it: the messages in their order, each with its
//! last body.

use super::*;
use crate::messenger::{param, template};

/// A message in a chat.
pub(in crate::messenger) struct Line {
    conversation: ConversationId,
    id: ClientMsgId,
    is_own: bool,
    body: String,
}

/// Every chat, and what went wrong in it.
#[derive(Default)]
pub(in crate::messenger) struct Chats {
    lines: Vec<Line>,
    /// The bodies of the replies that were edited above a newer message.
    edited_above: Vec<String>,
}

impl TestMessenger {
    /// The RICH bodies sent (not edits), in order: `(id, body)`.
    pub fn sent_rich(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The edits made: `(id, body)`.
    pub fn edits(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::EditRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The server has one more message.
    pub(super) fn line_added(&self, message: &Message) {
        self.lock().chats.lines.push(Line {
            conversation: message.conversation_id,
            id: message.client_msg_id,
            is_own: message.sender_id == self.me,
            body: message.body.clone().unwrap_or_default(),
        });
    }

    pub(super) fn line_edited(&self, conversation: ConversationId, id: ClientMsgId, body: &str) {
        let mut recorded = self.lock();
        let chats = &mut recorded.chats;
        let last = chats
            .lines
            .iter()
            .rfind(|line| line.conversation == conversation);
        let is_last = last.is_none_or(|line| line.id == id);
        let Some(line) = chats.lines.iter_mut().find(|line| line.id == id) else {
            return;
        };
        if !is_last && template(&line.body).starts_with("agent.reply@") {
            chats.edited_above.push(body.to_owned());
        }
        body.clone_into(&mut line.body);
    }

    /// The replies that were edited although a newer message stood below them.
    pub fn edited_above(&self) -> Vec<String> {
        self.lock().chats.edited_above.clone()
    }

    /// The owner's chat as a person reads it now: `> ` and the text of the owner, the text of a
    /// reply with its `[step status, …]`, or `card <template>`.
    pub fn chat(&self) -> Vec<String> {
        let conversation = self.conversation();
        let recorded = self.lock();
        let lines = recorded.chats.lines.iter();
        lines
            .filter(|line| line.conversation == conversation)
            .map(Line::read)
            .collect()
    }
}

impl Line {
    fn read(&self) -> String {
        if !self.is_own {
            return format!("> {}", self.body);
        }
        let template = template(&self.body);
        if template.is_empty() {
            return format!("sent: {}", self.body);
        }
        if !template.starts_with("agent.reply@") {
            return format!("card {template}");
        }
        let text = param(&self.body, "text").unwrap_or_default();
        let body: serde_json::Value = serde_json::from_str(&self.body).expect("a RICH body");
        let steps = body["params"]["steps"].as_array().into_iter().flatten();
        let steps: Vec<String> = steps
            .map(|step| format!("{} {}", step["label"], step["status"]).replace('"', ""))
            .collect();
        if steps.is_empty() {
            return text;
        }
        format!("{text} [{}]", steps.join(", "))
    }
}
