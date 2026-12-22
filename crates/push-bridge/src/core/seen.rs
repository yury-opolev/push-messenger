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

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> ConversationId {
        ConversationId(uuid::Uuid::from_u128(1))
    }

    fn last_seq() -> i64 {
        i64::try_from(SEEN).unwrap()
    }

    #[test]
    fn a_message_is_first_delivered_once() {
        let mut seen = Seen::default();
        assert!(seen.first_delivery(conversation(), 1));
        assert!(!seen.first_delivery(conversation(), 1));
    }

    #[test]
    fn the_oldest_message_is_forgotten_when_there_are_too_many() {
        let mut seen = Seen::default();
        for seq in 0..=last_seq() {
            assert!(seen.first_delivery(conversation(), seq));
        }
        assert_eq!(seen.messages.len(), SEEN);
        assert_eq!(seen.order.len(), SEEN);
        assert!(!seen.first_delivery(conversation(), 1), "still remembered");
        assert!(seen.first_delivery(conversation(), 0), "forgotten");
    }
}
