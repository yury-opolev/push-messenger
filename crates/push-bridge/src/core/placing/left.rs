//! The texts that still waited when an earlier run of the bridge ended. That run noted
//! only where they are; the server has the texts. Until they are read, newer texts of the
//! same chat wait behind them.

use std::time::Duration;

use push_sdk::{ConversationId, Message};
use uuid::Uuid;

use super::ContactDone;
use super::asking::is_away;
use crate::core::{Core, Internal, PRIVATE, RETRY_LONGEST, retry_delay};
use crate::messenger::{Messenger, Range};

/// A text left by an earlier run is answered only when it is not older than this.
const ANSWERED_WITHIN: Duration = Duration::from_secs(600);

impl<M: Messenger> Core<M> {
    /// Reads the texts an earlier run left, in the background.
    pub(in crate::core) fn take_up_left(&mut self) {
        for (conversation, range) in self.state.get().unhandled.waiting {
            let Ok(id) = Uuid::parse_str(&conversation) else {
                continue;
            };
            let conversation = ConversationId(id);
            self.contacts.waiting.left.insert(conversation, range);
            self.reads.block_left(conversation, range.0);
            let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
            tokio::spawn(async move {
                let texts = tokio::select! {
                    () = internal.closed() => return,
                    texts = read(messenger.as_ref(), conversation, range) => texts,
                };
                let done = ContactDone::Left(conversation, texts);
                let _ = internal.send(Internal::Contact(done));
            });
        }
    }

    /// The texts an earlier run left are read: each is handled like a new one, unless the
    /// server delivered it to this run too. One that is too old goes on without its text,
    /// and is counted if the backend would have got it.
    pub(super) async fn left_read(&mut self, conversation: ConversationId, texts: Vec<Message>) {
        tracing::info!(event = "left_texts_read", count = texts.len());
        let range = self.contacts.waiting.left.get(&conversation);
        let first = range.map(|range| range.0);
        // A read that failed, or was cut, lacks it: it holds then.
        let is_found = texts.iter().any(|text| text.seq == first);
        let oldest = self.clock.ago_us(ANSWERED_WITHIN);
        for mut text in texts {
            let is_old = text.server_ts.is_some_and(|stored| stored < oldest);
            if is_old && text.body.as_deref() != Some(PRIVATE) {
                text.body = None;
                text.attachments.clear();
            }
            self.on_message(text).await;
        }
        self.contacts.waiting.left.remove(&conversation);
        self.reads.left_is_read(conversation, is_found);
        self.go_on(|(_, chat)| chat == conversation).await;
    }
}

/// Asks until the server answers; nothing when it refuses.
async fn read<M: Messenger>(
    messenger: &M,
    conversation: ConversationId,
    range: Range,
) -> Vec<Message> {
    let mut missed = 0;
    loop {
        match messenger.texts_in(conversation, range).await {
            Ok(texts) => return texts,
            Err(error) if is_away(&error) => missed += 1,
            Err(error) => {
                tracing::warn!(event = "left_texts_failed", code = error.code());
                return Vec::new();
            }
        }
        tokio::time::sleep(retry_delay(missed).unwrap_or(RETRY_LONGEST)).await;
    }
}
