//! Edits in the test messenger: it plays the server for them.

use super::*;

impl TestMessenger {
    /// The next edit is refused by the server for good.
    pub fn refuse_next_edit(&self) {
        self.lock().refuses_edit = true;
    }

    /// Plays the server for an edit of one of the agent's messages.
    pub(super) fn edited(&self, conversation: ConversationId, id: ClientMsgId, body: &str) {
        let is_refused = std::mem::take(&mut self.lock().refuses_edit);
        if is_refused {
            return self.outcome(Event::SendFailed {
                conversation_id: conversation,
                client_msg_id: self.last_edit(),
                kind: OutboxKind::Edit,
                error: server_error("window_expired"),
            });
        }
        self.line_edited(conversation, id, body);
        let mut message = self.own(conversation, MessageKind::Rich, body);
        message.client_msg_id = id;
        message.seq = self.stored_seq(id);
        self.outcome(Event::MessageEdited(message));
    }

    /// The id of the last edit, as the client gave it.
    pub(super) fn last_edit(&self) -> ClientMsgId {
        *self.lock().last_edit.get_or_insert_with(ClientMsgId::new)
    }

    fn own(&self, conversation: ConversationId, kind: MessageKind, body: &str) -> Message {
        let mut message = self.message(conversation, self.me, kind, body);
        message.status = MessageStatus::Sent;
        message
    }
}
