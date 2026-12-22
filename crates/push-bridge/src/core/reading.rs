//! What a person wrote, and how far the bridge marks it read. A text is read once the
//! agent takes it up or the bridge answers it. Positions are cumulative, so none goes past
//! a text that still waits.

use std::collections::{BTreeMap, HashMap};

use push_sdk::{ConversationId, Message};

use super::Core;
use crate::messenger::Messenger;

#[derive(Default)]
pub(super) struct ReadMarks {
    chats: HashMap<ConversationId, Chat>,
    /// The owner's prompts that the backend has not answered.
    prompts: usize,
    /// The texts of the prompt sent while no other one was out.
    starting: Vec<i64>,
}

#[derive(Default)]
struct Chat {
    /// The texts that wait; `true`: handed to the backend, which has not taken it yet.
    waiting: BTreeMap<i64, bool>,
    /// The highest text taken up or answered.
    done: i64,
    /// The position marked.
    marked: i64,
}

impl Chat {
    fn take(&mut self, seq: i64) {
        self.waiting.remove(&seq);
        self.done = self.done.max(seq);
    }

    /// The position to mark now: up to the last text done, before the first that waits.
    fn due(&self) -> Option<i64> {
        let first = self.waiting.keys().next();
        let position = first.map_or(self.done, |first| self.done.min(first - 1));
        (position > self.marked).then_some(position)
    }
}

impl ReadMarks {
    fn chat(&mut self, conversation: ConversationId) -> &mut Chat {
        self.chats.entry(conversation).or_default()
    }

    /// `message` waits.
    pub(super) fn waits(&mut self, message: &Message) {
        if let Some(seq) = message.seq {
            let chat = self.chat(message.conversation_id);
            chat.waiting.entry(seq).or_insert(false);
        }
    }

    /// The backend has `seq`, and says when it takes it.
    pub(super) fn hand_over(&mut self, (conversation, seq): (ConversationId, i64)) {
        self.chat(conversation).waiting.insert(seq, true);
    }

    /// The backend took what was handed to it; nothing for a text that was not.
    fn take_handed(&mut self, (conversation, seq): (ConversationId, i64)) {
        let chat = self.chat(conversation);
        if chat.waiting.get(&seq) == Some(&true) {
            chat.take(seq);
        }
    }
}

impl<M: Messenger> Core<M> {
    /// The agent took up, or the bridge answered, the texts `seqs` of `conversation`.
    pub(super) fn read(&mut self, conversation: ConversationId, seqs: &[i64]) {
        let chat = self.reads.chat(conversation);
        for seq in seqs {
            chat.take(*seq);
        }
        self.mark_due(conversation);
    }

    /// [`Self::read`] of the owner's texts.
    pub(super) fn owner_read(&mut self, seqs: &[i64]) {
        self.read(self.conversation, seqs);
    }

    /// The backend took a contact's text.
    pub(super) fn contact_text_taken(&mut self, mark: (ConversationId, i64)) {
        self.reads.take_handed(mark);
        self.mark_due(mark.0);
    }

    /// The text `seq` waits no longer and is never taken: the position does not move to
    /// it, but no longer stops before it.
    pub(super) fn forget_text(&mut self, conversation: ConversationId, seq: Option<i64>) {
        if let Some(seq) = seq {
            self.reads.chat(conversation).waiting.remove(&seq);
            self.mark_due(conversation);
        }
    }

    /// A contact's text was decided on: unless it was read or handed to the backend, it
    /// never will be.
    pub(super) fn forget_unless_handed(&mut self, conversation: ConversationId, seq: Option<i64>) {
        let chat = self.reads.chat(conversation);
        if seq.is_some_and(|seq| chat.waiting.get(&seq) == Some(&false)) {
            self.forget_text(conversation, seq);
        }
    }

    /// The owner's texts `seqs` go to the backend as a prompt.
    pub(super) fn prompt_sent(&mut self, seqs: &[i64]) {
        self.reads.prompts += 1;
        if self.reads.prompts == 1 {
            self.reads.starting = seqs.to_vec();
        }
    }

    /// The backend answered the prompt of `seqs`: no turn that starts now is theirs.
    pub(super) fn prompt_answered(&mut self, seqs: &[i64]) {
        self.reads.prompts = self.reads.prompts.saturating_sub(1);
        if self.reads.starting == seqs {
            self.reads.starting.clear();
        }
    }

    /// A prompted turn began (the call that sent it returns when the turn ends). It is the
    /// owner's when theirs is the only prompt out; else its answer says.
    pub(super) fn prompted_turn_started(&mut self) {
        if self.reads.prompts == 1 && self.contacts.waiting.has_nothing_untaken() {
            let seqs = std::mem::take(&mut self.reads.starting);
            self.owner_read(&seqs);
        }
    }

    /// Tells the server how far `conversation` is read. A failure is logged and tried
    /// again with the next text; it holds nothing up.
    fn mark_due(&mut self, conversation: ConversationId) {
        let Some(position) = self.reads.chat(conversation).due() else {
            return;
        };
        match self.messenger.mark_read(conversation, position) {
            Ok(()) => self.reads.chat(conversation).marked = position,
            Err(error) => tracing::warn!(event = "mark_read_failed", code = error.code()),
        }
    }
}
