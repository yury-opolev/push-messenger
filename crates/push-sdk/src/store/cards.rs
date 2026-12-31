//! Cards in the local store.

use push_proto::v1::{ContentType, Deliver};
use rusqlite::params;

use super::{Store, bytes};
use crate::SdkError;
use crate::model::{Message, MessageKind};

impl Store {
    /// An answer stored by the server closes its card: the card's `answer_seq` is set
    /// unless it was answered already. The card if it changed.
    pub fn mark_answered(&mut self, answer: &Message) -> Result<Option<Message>, SdkError> {
        let (MessageKind::Answer, Some(seq), Some(card_seq)) =
            (answer.kind, answer.seq, answer.card_seq)
        else {
            return Ok(None);
        };
        let changed = self.conn.execute(
            "UPDATE message SET answer_seq = ?3
             WHERE conversation_id = ?1 AND seq = ?2 AND content_type = 3 AND answer_seq IS NULL",
            params![bytes(answer.conversation_id.0), card_seq, seq],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.message_at(answer.conversation_id, card_seq)
    }
}

pub(super) fn content_type_code(entry: &Deliver) -> i64 {
    match entry.content_type() {
        ContentType::SystemEvent => MessageKind::System,
        ContentType::Rich => MessageKind::Rich,
        ContentType::Answer => MessageKind::Answer,
        ContentType::Text | ContentType::Unspecified => MessageKind::Text,
    }
    .code()
}

/// An answer's card: the entry's `target_seq`. Nothing for any other entry.
pub(super) fn card_seq(entry: &Deliver) -> Option<i64> {
    (entry.content_type() == ContentType::Answer)
        .then_some(entry.target_seq)
        .flatten()
}
