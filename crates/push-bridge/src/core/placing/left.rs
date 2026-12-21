//! The texts that still waited when an earlier run of the bridge ended. That run noted
//! only where they are; the server has the texts. Until they are read again, newer texts
//! of the same chat wait behind them.

use std::time::Duration;

use push_sdk::{ConversationId, Message};
use uuid::Uuid;

use super::ContactDone;
use super::asking::is_away;
use crate::core::{Core, Internal, RETRY_LONGEST, retry_delay};
use crate::messenger::Messenger;

/// A text left by an earlier run is answered only when it is not older than this.
const ANSWERED_WITHIN: Duration = Duration::from_secs(600);

impl<M: Messenger> Core<M> {
    /// Reads the texts an earlier run left, in the background.
    pub(in crate::core) fn take_up_left(&mut self) {
        let marks = self.state.get().unhandled.waiting;
        for (conversation, seq) in &marks {
            let Ok(id) = Uuid::parse_str(conversation) else {
                continue;
            };
            self.contacts.waiting.left.insert(ConversationId(id), *seq);
            self.read_left(ConversationId(id), *seq);
        }
        self.contacts.waiting.marked = marks;
    }

    fn read_left(&self, conversation: ConversationId, seq: i64) {
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let texts = tokio::select! {
                () = internal.closed() => return,
                texts = read(messenger.as_ref(), conversation, seq) => texts,
            };
            let done = ContactDone::Left {
                conversation,
                texts,
            };
            let _ = internal.send(Internal::Contact(done));
        });
    }

    /// The texts an earlier run left are read; `None`: the server does not give them.
    pub(super) async fn left_read(
        &mut self,
        conversation: ConversationId,
        texts: Option<Vec<Message>>,
    ) {
        if texts.is_none() {
            self.save(|state| state.unhandled.lose(None, 1));
        }
        let waiting = &mut self.contacts.waiting;
        waiting.left.remove(&conversation);
        // A text the server delivered to this run too is answered whatever its age.
        let mut newer = waiting.take_texts(conversation);
        let mut left = texts.unwrap_or_default();
        left.retain(|text| {
            !newer
                .iter()
                .any(|new| new.client_msg_id == text.client_msg_id)
        });
        let oldest = self.clock.ago_us(ANSWERED_WITHIN);
        let is_young = |text: &Message| text.server_ts.is_none_or(|stored| stored >= oldest);
        let (young, old): (Vec<_>, Vec<_>) = left.into_iter().partition(is_young);
        self.forget_old(&old);
        tracing::info!(event = "left_texts_read", count = young.len());
        newer.extend(young);
        newer.sort_by_key(|text| text.seq);
        for text in newer {
            self.keep(text);
        }
        for key in self.contacts.waiting.chats_in(conversation) {
            self.drain(key).await;
        }
    }

    fn forget_old(&self, old: &[Message]) {
        if old.is_empty() {
            return;
        }
        tracing::info!(event = "left_texts_too_old", count = old.len());
        self.save(|state| {
            for text in old {
                state.unhandled.lose(Some(text.sender_id), 1);
            }
        });
    }
}

/// Asks until the server answers; `None` when it refuses.
async fn read<M: Messenger>(
    messenger: &M,
    conversation: ConversationId,
    seq: i64,
) -> Option<Vec<Message>> {
    let mut missed = 0;
    loop {
        match messenger.texts_since(conversation, seq).await {
            Ok(texts) => return Some(texts),
            Err(error) if is_away(&error) => missed += 1,
            Err(error) => {
                tracing::warn!(event = "left_texts_failed", code = error.code());
                return None;
            }
        }
        tokio::time::sleep(retry_delay(missed).unwrap_or(RETRY_LONGEST)).await;
    }
}
