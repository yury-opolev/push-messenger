//! The chats where a message was refused: what the owner was told, and what the agent has
//! yet to hear.

use std::collections::HashMap;
use std::time::Duration;

use push_sdk::ConversationId;
use tokio::time::Instant;

use super::words::{self, Refusal};

/// The owner gets at most one note about the limit of a chat in this time: at the limit
/// messages go through and are refused in turn.
const LIMIT_NOTES: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
struct Chat {
    /// The owner had a note since a message went through there.
    is_owner_told: bool,
    limit_noted: Option<Instant>,
    /// The refusal the agent has yet to hear of, and whether no later message went through.
    lost: Option<(Refusal, bool)>,
}

impl Chat {
    /// Whether the owner gets a note about `refusal` now.
    fn note(&mut self, refusal: &Refusal) -> bool {
        let is_limit = refusal.is_limit();
        let noted = self.limit_noted;
        let is_lately = noted.is_some_and(|noted| noted.elapsed() < LIMIT_NOTES);
        if self.is_owner_told || (is_limit && is_lately) {
            return false;
        }
        self.told(is_limit);
        true
    }

    fn told(&mut self, is_limit: bool) {
        self.is_owner_told = true;
        if is_limit {
            self.limit_noted = Some(Instant::now());
        }
    }
}

#[derive(Default)]
pub(super) struct Chats {
    chats: HashMap<ConversationId, Chat>,
    /// When the session started (Unix ms); it knows of no message asked for before.
    session_since: i64,
    /// When the owner last stopped the agent, or its program started (Unix ms): the tool
    /// calls of before are given up.
    stopped_at: i64,
}

impl Chats {
    fn chat(&mut self, conversation: ConversationId) -> &mut Chat {
        self.chats.entry(conversation).or_default()
    }

    pub(super) fn went_through(&mut self, conversation: ConversationId) {
        if let Some(chat) = self.chats.get_mut(&conversation) {
            chat.is_owner_told = false;
            if let Some((_, is_last)) = &mut chat.lost {
                *is_last = false;
            }
        }
    }

    /// The agent hears of `refusal`, of a message asked for at `asked_ms`, with the next
    /// text of the chat, unless another session asked for it.
    pub(super) fn keep(&mut self, conversation: ConversationId, refusal: Refusal, asked_ms: i64) {
        if asked_ms > self.session_since {
            self.chat(conversation).lost = Some((refusal, true));
        }
    }

    pub(super) fn take_line(&mut self, conversation: ConversationId) -> Option<String> {
        let chat = self.chats.get_mut(&conversation)?;
        let (refusal, is_last) = chat.lost.take()?;
        Some(words::line(&refusal, is_last))
    }

    /// Whether the owner gets a note about `refusal` now: one until a message there goes
    /// through, and one in [`LIMIT_NOTES`] about the limit.
    pub(super) fn note(&mut self, conversation: ConversationId, refusal: &Refusal) -> bool {
        self.chat(conversation).note(refusal)
    }

    /// The owner heard of `refusal` in other words.
    pub(super) fn told(&mut self, conversation: ConversationId, refusal: &Refusal) {
        self.chat(conversation).told(refusal.is_limit());
    }

    pub(super) fn stopped(&mut self, now_ms: i64) {
        self.stopped_at = now_ms;
    }

    /// Whether nobody hears the answer of a tool call made at `asked_ms`.
    pub(super) fn is_given_up(&self, asked_ms: i64) -> bool {
        asked_ms <= self.stopped_at
    }

    pub(super) fn new_session(&mut self, now_ms: i64) {
        self.session_since = now_ms;
        for chat in self.chats.values_mut() {
            chat.lost = None;
        }
    }
}
