//! The delivered messages remembered, so that a re-delivery is handled once.

use std::collections::{HashSet, VecDeque};

use push_sdk::ConversationId;

/// How many are remembered.
const SEEN: usize = 10_000;

#[derive(Default)]
pub(super) struct Seen {
    messages: HashSet<(ConversationId, i64)>,
    order: VecDeque<(ConversationId, i64)>,
}

impl Seen {
    /// Remembers a delivered message; `false` when it was handled already.
    pub(super) fn first_delivery(&mut self, conversation: ConversationId, seq: i64) -> bool {
        if !self.messages.insert((conversation, seq)) {
            return false;
        }
        self.order.push_back((conversation, seq));
        if self.order.len() > SEEN
            && let Some(oldest) = self.order.pop_front()
        {
            self.messages.remove(&oldest);
        }
        true
    }
}
