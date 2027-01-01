//! The texts that are with the backend, and when the turn of each one begins. Only a text whose
//! turn did not begin may run again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use push_sdk::ConversationId;
use tokio::time::Instant;

use super::ledger::Mark;
use crate::backend::{Asker, BackendError, ErrorKind};
use crate::core::{Core, Input};
use crate::messenger::Messenger;
use crate::unhandled::Stage;

/// A prompted turn is the owner's once their prompt has stayed out this long: a refusal of
/// a busy agent comes at once.
const PROMPT_TAKEN: Duration = Duration::from_secs(1);

/// The answered prompts that are remembered.
const MOST_OVER: usize = 8;

/// The texts that are with the backend.
#[derive(Default)]
pub(super) struct Prompts {
    /// The owner's that the backend has not answered, in the order they went out.
    out: Vec<Prompt>,
    /// The owner's that went into the running turn.
    steered: Vec<Prompt>,
    /// When the running prompted turn counts from: its start, or the answer that left one
    /// prompt out.
    started: Option<Instant>,
    /// The program says by itself which prompt begins, so nothing is to be guessed.
    is_begin_told: bool,
    /// The last ones that were answered before the program said that they began: its answer can
    /// overtake that.
    over: VecDeque<String>,
    /// The contacts' texts.
    contacts: HashSet<Mark>,
}

/// One or more of the owner's texts that went out together.
struct Prompt {
    text: String,
    seqs: Vec<i64>,
    has_begun: bool,
    /// Some turn started since it went out.
    saw_turn: bool,
}

impl Prompt {
    fn of(input: &Input) -> Self {
        Self {
            text: input.text.trim().to_owned(),
            seqs: input.seqs.clone(),
            has_begun: false,
            saw_turn: false,
        }
    }
}

impl Prompts {
    /// The texts of the prompt whose turn started: the only one out.
    pub(super) fn running(&self) -> Option<&[i64]> {
        match self.out.as_slice() {
            [prompt] if self.started.is_some() => Some(&prompt.seqs),
            _ => None,
        }
    }

    /// How far each contact's text that is with the backend came.
    pub(super) fn contact_stages(
        &self,
        chats: &HashMap<ConversationId, super::Chat>,
    ) -> Vec<(Mark, Stage)> {
        let stage = |mark: &Mark| {
            let chat = chats.get(&mark.0);
            let waits = chat.is_some_and(|chat| chat.waiting.contains_key(&mark.1));
            if waits { Stage::Handed } else { Stage::Begun }
        };
        let contacts = self.contacts.iter();
        contacts.map(|mark| (*mark, stage(mark))).collect()
    }

    /// The program says that the turn of the chat's `text` began, or that it went into the running
    /// one. The texts of that prompt. When none has this text, it counts as the oldest one: that
    /// one does not run twice then.
    fn begins(&mut self, text: &str) -> Option<Vec<i64>> {
        self.is_begin_told = true;
        let is_it = |prompt: &Prompt| prompt.text == text.trim();
        let is_open = |prompt: &Prompt| !prompt.has_begun;
        let mut out = self.out.iter();
        let index = out.position(|prompt| is_open(prompt) && is_it(prompt));
        let index = index.or_else(|| {
            let is_known = self.out.iter().chain(&self.steered).any(is_it);
            let oldest = self.out.iter().position(is_open);
            oldest.filter(|_| !is_known)
        })?;
        self.out[index].has_begun = true;
        Some(self.out[index].seqs.clone())
    }

    /// Whether the prompt with this text was answered already. It counts once.
    fn is_over(&mut self, text: &str) -> bool {
        let at = self.over.iter().position(|over| over == text.trim());
        at.is_some_and(|at| self.over.remove(at).is_some())
    }

    fn note_over(&mut self, prompt: &Prompt) {
        if prompt.has_begun {
            return;
        }
        if self.over.len() == MOST_OVER {
            self.over.pop_front();
        }
        self.over.push_back(prompt.text.clone());
    }

    /// The backend answered the prompt of `seqs`. Whether its turn began, as far as one can know.
    fn answered(&mut self, seqs: &[i64]) -> bool {
        let index = self.out.iter().position(|prompt| prompt.seqs == seqs);
        let prompt = index.map(|index| self.out.remove(index));
        if let Some(prompt) = &prompt {
            self.note_over(prompt);
        }
        // A turn that started may be the one of the prompt left, so its time counts anew: a
        // refusal of that one still comes first.
        let is_alone = self.out.len() == 1;
        let started = self.started.filter(|_| is_alone);
        self.started = started.map(|_| Instant::now());
        let may_have_begun = |prompt: Prompt| prompt.saw_turn && !self.is_begin_told;
        prompt.is_some_and(|prompt| prompt.has_begun || may_have_begun(prompt))
    }
}

impl<M: Messenger> Core<M> {
    /// The owner's `input` goes to the backend. That is noted before the backend has it.
    pub(in crate::core) fn prompt_sent(&mut self, input: &Input) {
        self.reads.prompts.out.push(Prompt::of(input));
        self.owner_stage(&input.seqs, Stage::Handed);
    }

    /// The same for a text that is to go into the running turn.
    pub(in crate::core) fn steer_sent(&mut self, seqs: &[i64]) {
        self.owner_stage(seqs, Stage::Handed);
    }

    /// The backend does not have the texts `seqs`, or not yet.
    pub(in crate::core) fn owner_waits(&mut self, seqs: &[i64]) {
        self.owner_stage(seqs, Stage::Known);
    }

    fn owner_stage(&mut self, seqs: &[i64], stage: Stage) {
        self.stage(self.conversation, seqs, stage);
    }

    fn stage(&mut self, chat: ConversationId, seqs: &[i64], stage: Stage) {
        for seq in seqs {
            self.reads.progress.ledger.set((chat, *seq), stage);
        }
        self.reads.is_changed = true;
        self.note_progress();
    }

    /// The turn of the owner's texts `seqs` began: they are read, and never run again.
    fn owner_begun(&mut self, seqs: &[i64]) {
        for seq in seqs {
            self.reads.chat(self.conversation).take(*seq);
        }
        self.mark_due(self.conversation);
        self.owner_stage(seqs, Stage::Begun);
    }

    /// The program says that a prompt of the chat began.
    pub(in crate::core) fn program_began(&mut self, text: &str) {
        let Some(seqs) = self.reads.prompts.begins(text) else {
            return if self.reads.prompts.is_over(text) {
                self.work.is_asked_by(Asker::Person);
            } else {
                self.work.prompt_began(Asker::Person, Vec::new());
            };
        };
        self.owner_begun(&seqs);
        self.work.prompt_began(Asker::Person, seqs);
    }

    /// The backend answered the prompt of `seqs`. Whether its turn began.
    pub(in crate::core) fn prompt_answered(&mut self, seqs: &[i64]) -> bool {
        let did_begin = self.reads.prompts.answered(seqs);
        if did_begin && self.turn.is_some() {
            self.work.is_asked_by(Asker::Person);
        }
        did_begin
    }

    /// A turn started while a prompt of the owner was out, and the program does not say itself
    /// whose turn it is.
    pub(in crate::core) fn is_owners_turn(&self) -> bool {
        let prompts = &self.reads.prompts;
        !prompts.is_begin_told && prompts.out.iter().any(|prompt| prompt.saw_turn)
    }

    /// A prompt of the owner is with the backend, which did not answer it.
    pub(in crate::core) fn has_prompt_out(&self) -> bool {
        !self.reads.prompts.out.is_empty()
    }

    /// A prompt of the owner went out, and no turn started since.
    pub(in crate::core) fn has_waiting_prompt(&self) -> bool {
        let waits = |prompt: &Prompt| !prompt.has_begun && !prompt.saw_turn;
        self.reads.prompts.out.iter().any(waits)
    }

    /// The running turn took `input`.
    pub(in crate::core) fn steered(&mut self, input: &Input) {
        self.owner_begun(&input.seqs);
        self.work.is_asked_by(Asker::Person);
        self.reads.prompts.steered.push(Prompt::of(input));
    }

    /// The backend failed with a text of the owner. When an attached program closed, a text whose
    /// turn did not begin comes again at the next start.
    pub(in crate::core) fn owner_text_failed(
        &mut self,
        error: &BackendError,
        seqs: &[i64],
        did_begin: bool,
    ) {
        if !self.is_program_gone(error) {
            self.backend_failed(error);
            self.owner_read(seqs);
            self.prompt_of_work_failed(seqs, did_begin);
        } else if did_begin {
            self.owner_begun(seqs);
        } else {
            self.owner_waits(seqs);
        }
    }

    /// The program of an attached session closed, and this bridge ends with it.
    pub(in crate::core) fn is_program_gone(&self, error: &BackendError) -> bool {
        self.backend.is_attached() && error.kind == ErrorKind::NotRunning
    }

    /// A prompted turn began (the call that sent it returns when the turn ends).
    pub(in crate::core) fn prompted_turn_started(&mut self) {
        let prompts = &mut self.reads.prompts;
        prompts.started = Some(Instant::now());
        for prompt in &mut prompts.out {
            prompt.saw_turn = true;
        }
    }

    /// The turn that started is over.
    pub(in crate::core) fn prompted_turn_ended(&mut self) {
        self.reads.prompts.started = None;
    }

    /// The backend says that the turn ended: so did what went into it.
    pub(in crate::core) fn turn_is_over(&mut self) {
        self.prompted_turn_ended();
        self.reads.turn_from_before_ended();
        for prompt in std::mem::take(&mut self.reads.prompts.steered) {
            self.owner_read(&prompt.seqs);
        }
    }

    /// The turn is the owner's when their prompt is still out a moment later, and no
    /// contact's text may have started it. A program that says what begins needs no guess.
    pub(in crate::core) fn read_started(&mut self) {
        let prompts = &self.reads.prompts;
        let is_due = prompts
            .started
            .is_some_and(|started| started.elapsed() >= PROMPT_TAKEN);
        if !is_due || prompts.is_begin_told || !self.contacts.waiting.has_nothing_untaken() {
            return;
        }
        if let Some(seqs) = prompts.running().map(<[i64]>::to_vec) {
            self.owner_begun(&seqs);
        }
    }

    /// A contact's text goes to the backend. While the program says itself what becomes of it
    /// (`is_gated`), no word means that nobody decided on it.
    pub(in crate::core) fn contact_text_sent(&mut self, mark: Mark, is_gated: bool) {
        self.reads.hand_over(mark);
        self.reads.prompts.contacts.insert(mark);
        if !is_gated {
            self.stage(mark.0, &[mark.1], Stage::Handed);
        }
    }

    /// The backend is done with the contact's text at `mark`, or its program is gone.
    pub(in crate::core) fn contact_text_answered(&mut self, mark: Mark, is_gone: bool) {
        self.reads.prompts.contacts.remove(&mark);
        match self.reads.progress.ledger.stage(mark) {
            Some(Stage::Handed) if is_gone => self.stage(mark.0, &[mark.1], Stage::Known),
            Some(Stage::Handed | Stage::Begun) if !is_gone => self.reads.finish(mark),
            _ => {}
        }
    }

    /// The backend took a contact's text: its turn begins.
    pub(in crate::core) fn contact_text_taken(&mut self, mark: Mark) {
        self.reads.take_handed(mark);
        if self.reads.prompts.contacts.contains(&mark) {
            self.stage(mark.0, &[mark.1], Stage::Begun);
        } else {
            self.reads.finish(mark);
        }
        self.mark_due(mark.0);
    }

    /// Nothing more comes of a contact's text.
    pub(in crate::core) fn contact_text_over(&mut self, mark: Mark) {
        self.reads.take_handed(mark);
        self.reads.finish(mark);
        self.mark_due(mark.0);
    }
}
