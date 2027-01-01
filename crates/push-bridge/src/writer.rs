//! What an agent does in a turn as a sequence of messages: each stretch of text is one, and so are
//! the steps in a row. A message grows while it is the newest one of the chat. What comes after
//! another message goes on below that.

use std::collections::VecDeque;

use push_sdk::ClientMsgId;
use tokio::time::Instant;

use crate::backend::{BackendEvent, TextFormat};
use crate::messenger::Place;
use crate::render::passage::Passage;
use crate::render::{EDIT_INTERVAL, THINKING_TAIL};

mod block;

use block::{Block, Content, Next, Sent, Waiting};
pub(crate) use block::{Step, step_of};

/// What a message says that has only thinking.
const ONLY_THINKING: &str = "(no text followed)";

/// What became of a message or an edit.
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    /// It is on its way with this id.
    Taken(ClientMsgId),
    /// Not now, for example because the disk is full.
    Later,
    Never,
}

fn cursor_of(event: &BackendEvent) -> Option<u64> {
    match event {
        BackendEvent::AgentMessage { cursor, .. } => Some(*cursor),
        _ => None,
    }
}

/// Where the messages go.
pub(crate) trait Outlet {
    fn place(&self, id: ClientMsgId) -> Place;
    fn send(&self, body: &str) -> Outcome;
    /// Changes the message `id`; never, when a newer one is below it.
    fn edit(&self, id: ClientMsgId, body: &str) -> Outcome;
}

/// An edit that is on its way, of a message that is left already.
struct Unsure {
    message: ClientMsgId,
    edit: ClientMsgId,
    /// What the message has only with the edit.
    block: Block,
}

/// How things are as the writer writes.
#[derive(Clone, Copy)]
pub(crate) struct Moment {
    pub(crate) now: Instant,
    pub(crate) is_connected: bool,
    /// The server takes few more writes: only what must be written goes out.
    pub(crate) is_near_limit: bool,
    /// Another message follows at once: everything so far goes out above it.
    pub(crate) is_last_call: bool,
}

/// The messages that are not complete yet, oldest first. Only the last one can grow.
pub(crate) struct Writer {
    format: TextFormat,
    blocks: VecDeque<Block>,
    /// It goes out with the message that follows it.
    thinking: String,
    /// Steps that ended inside a text: they follow it.
    late_steps: Vec<Step>,
    unsure: Vec<Unsure>,
    background: Vec<BackendEvent>,
    /// The last time that something went out.
    written: Option<Instant>,
}

impl Writer {
    pub(crate) fn new(format: TextFormat) -> Self {
        Self {
            format,
            blocks: VecDeque::new(),
            thinking: String::new(),
            late_steps: Vec::new(),
            unsure: Vec::new(),
            background: Vec::new(),
            written: None,
        }
    }

    pub(crate) fn text(&mut self, delta: &str, now: Instant) {
        if let Some(Content::Text(text)) = self.growing() {
            return text.push(delta, now);
        }
        let delta = delta.trim_start_matches(['\r', '\n']);
        if !delta.trim().is_empty() {
            self.close();
            let mut text = Passage::new(self.format, now);
            text.push(delta, now);
            self.begin(Content::Text(text));
        }
    }

    pub(crate) fn thinking(&mut self, delta: &str) {
        if self.thinking.is_empty() && delta.trim().is_empty() {
            return;
        }
        self.close();
        self.thinking.push_str(delta);
        // Twice the tail, so masking sees whole secrets around the cut.
        let count = self.thinking.chars().count();
        if count > 4 * THINKING_TAIL {
            let skipped = count - 2 * THINKING_TAIL;
            self.thinking = self.thinking.chars().skip(skipped).collect();
        }
    }

    /// A step that is over.
    pub(crate) fn step(&mut self, step: Step) {
        match self.growing() {
            Some(Content::Text(_)) => self.late_steps.push(step),
            Some(Content::Steps(steps)) => steps.push(step),
            None => self.begin(Content::Steps(vec![step])),
        }
    }

    /// The text that grows is complete.
    pub(crate) fn end_text(&mut self) {
        if let Some(Content::Text(_)) = self.growing() {
            self.end_block();
            let steps = std::mem::take(&mut self.late_steps);
            if !steps.is_empty() {
                self.begin(Content::Steps(steps));
            }
        }
    }

    /// Something happened in the background. It cuts no sentence. The messages of the agent wait in
    /// the order of their cursors, each once.
    pub(crate) fn in_background(&mut self, event: BackendEvent) {
        let Some(cursor) = cursor_of(&event) else {
            return self.background.push(event);
        };
        let waits = self
            .background
            .iter()
            .position(|other| cursor_of(other) >= Some(cursor));
        match waits {
            Some(at) if cursor_of(&self.background[at]) == Some(cursor) => {}
            Some(at) => self.background.insert(at, event),
            None => self.background.push(event),
        }
    }

    /// Whether what happens in the background has to wait: a text runs, or something waits already.
    pub(crate) fn has_background_to_wait(&mut self) -> bool {
        self.is_in_text() || !self.background.is_empty()
    }

    fn is_in_text(&mut self) -> bool {
        matches!(self.growing(), Some(Content::Text(_)))
    }

    /// What happened in the background, unless a text runs. `is_now`: also then.
    pub(crate) fn take_background(&mut self, is_now: bool) -> VecDeque<BackendEvent> {
        if self.is_in_text() && !is_now {
            return VecDeque::new();
        }
        std::mem::take(&mut self.background).into()
    }

    /// What could not be shown waits on.
    pub(crate) fn put_back(&mut self, events: VecDeque<BackendEvent>) {
        self.background.splice(0..0, events);
    }

    /// What follows is a new message.
    pub(crate) fn close(&mut self) {
        self.end_text();
        self.end_block();
    }

    /// The bridge's own words about the turn, as a message of their own.
    pub(crate) fn say(&mut self, text: &str, now: Instant) {
        self.close();
        let mut passage = Passage::new(TextFormat::Plain, now);
        passage.push(text, now);
        self.begin(Content::Text(passage));
        self.end_block();
    }

    /// The turn is over.
    pub(crate) fn finish(&mut self, now: Instant) {
        self.close();
        if !self.thinking.trim().is_empty() {
            self.say(ONLY_THINKING, now);
        }
        self.thinking.clear();
    }

    fn growing(&mut self) -> Option<&mut Content> {
        let last = self.blocks.back_mut().filter(|block| !block.is_closed)?;
        Some(&mut last.content)
    }

    fn end_block(&mut self) {
        if let Some(last) = self.blocks.back_mut() {
            last.is_closed = true;
        }
    }

    fn begin(&mut self, content: Content) {
        let thinking = std::mem::take(&mut self.thinking);
        self.blocks.push_back(Block::new(content, thinking));
    }

    /// Sends and changes what is due.
    pub(crate) fn write(&mut self, outlet: &impl Outlet, moment: Moment) {
        while self.write_one(outlet, moment) {}
    }

    /// Whether there may be more to do.
    fn write_one(&mut self, outlet: &impl Outlet, moment: Moment) -> bool {
        let Some(front) = self.blocks.front() else {
            return false;
        };
        match front.sent.as_ref().map(|sent| sent.id) {
            None => self.send_first(outlet, moment),
            Some(id) => self.update_first(outlet, moment, id),
        }
    }

    fn send_first(&mut self, outlet: &impl Outlet, moment: Moment) -> bool {
        let front = &mut self.blocks[0];
        if moment.is_near_limit && !moment.is_last_call && front.may_end_soon(moment.now) {
            return false;
        }
        let end = front.end(0, moment.now);
        let is_closed = front.is_closed;
        if front.content.is_blank(end) {
            if is_closed {
                self.blocks.pop_front();
            }
            return is_closed;
        }
        let (end, is_full) = front.page(end);
        match outlet.send(&front.body(end)) {
            Outcome::Taken(id) => front.sent = Some(Sent::new(id, end, is_full)),
            Outcome::Later => return false,
            Outcome::Never => self.leave_first(end),
        }
        self.written = Some(moment.now);
        true
    }

    /// Nothing is rendered before it is clear that something can go out.
    fn update_first(&mut self, outlet: &impl Outlet, moment: Moment, id: ClientMsgId) -> bool {
        let front = &mut self.blocks[0];
        let Some(sent) = &front.sent else {
            return false;
        };
        let shown = sent.shown;
        if sent.is_page_complete() {
            let rest = front.split(shown, false);
            self.blocks[0] = rest;
            return true;
        }
        let place = outlet.place(id);
        if place != Place::Passed && !self.is_due(moment) {
            return false;
        }
        let end = self.blocks[0].end(shown, moment.now);
        if end == shown {
            return self.is_first_done(moment);
        }
        match self.next(place, moment) {
            Next::Wait => false,
            Next::Edit => self.edit_first(outlet, moment, (id, end)),
            Next::Leave => {
                self.leave_first(shown);
                true
            }
        }
    }

    fn next(&self, place: Place, moment: Moment) -> Next {
        let sent = self.blocks[0].sent.as_ref();
        sent.map_or(Next::Wait, |sent| sent.next(place, moment))
    }

    fn edit_first(
        &mut self,
        outlet: &impl Outlet,
        moment: Moment,
        (id, end): (ClientMsgId, usize),
    ) -> bool {
        let front = &mut self.blocks[0];
        let (end, is_full) = front.page(end);
        let body = front.body(end);
        let Some(sent) = &mut front.sent else {
            return false;
        };
        let shown = sent.shown;
        match outlet.edit(id, &body) {
            Outcome::Taken(edit) => sent.edited(edit, end, is_full),
            Outcome::Later => return false,
            Outcome::Never => self.leave_first(shown),
        }
        self.written = Some(moment.now);
        true
    }

    /// An open message changes now and then. A closed one gets its last change at once.
    fn is_due(&self, moment: Moment) -> bool {
        let is_paused = self
            .written
            .is_some_and(|written| moment.now.saturating_duration_since(written) < EDIT_INTERVAL);
        self.blocks[0].is_closed || moment.is_last_call || !(is_paused || moment.is_near_limit)
    }

    /// The first block is in the chat as it is. It goes when nothing of it can come back.
    fn is_first_done(&mut self, moment: Moment) -> bool {
        let front = &self.blocks[0];
        let waiting = front.sent.as_ref().and_then(|sent| sent.waiting);
        let is_settled = !matches!(waiting, Some(Waiting::Edit(_))) || moment.is_last_call;
        let is_done = front.is_closed && is_settled;
        if is_done {
            self.keep_unsure(0);
            self.blocks.pop_front();
        }
        is_done
    }

    /// The first message stays as it is, with its first `end` characters or steps. The rest is a
    /// new one.
    fn leave_first(&mut self, end: usize) {
        self.leave(0, end);
    }

    fn leave(&mut self, at: usize, end: usize) {
        self.keep_unsure(at);
        let rest = self.blocks[at].split(end, true);
        self.blocks[at] = rest;
    }

    /// The message of a block is left while an edit of it is on its way. The server can still refuse it.
    fn keep_unsure(&mut self, at: usize) {
        let block = &self.blocks[at];
        let Some(sent) = &block.sent else {
            return;
        };
        if let Some(Waiting::Edit(edit)) = sent.waiting
            && sent.confirmed < sent.shown
        {
            self.unsure.push(Unsure {
                message: sent.id,
                edit,
                block: block.part(sent.confirmed, sent.shown),
            });
        }
    }

    /// The server has the message `id`.
    pub(crate) fn is_sent(&mut self, id: ClientMsgId) {
        if let Some((_, sent)) = self.sent(|sent| sent.id == id) {
            sent.confirm(|waiting| waiting == Waiting::Send);
        }
    }

    /// The server has the last edit of the message `id`.
    pub(crate) fn is_edited(&mut self, id: ClientMsgId) {
        self.unsure.retain(|unsure| unsure.message != id);
        if let Some((_, sent)) = self.sent(|sent| sent.id == id) {
            sent.confirm(|waiting| waiting != Waiting::Send);
        }
    }

    /// The server refused the message or the edit `id` for good. What only the edit had is not
    /// lost.
    pub(crate) fn is_refused(&mut self, id: ClientMsgId) {
        if let Some(at) = self.unsure.iter().position(|unsure| unsure.edit == id) {
            let lost = self.unsure.remove(at);
            return self.blocks.push_front(lost.block);
        }
        let is_edit = self.sent(|sent| sent.waiting == Some(Waiting::Edit(id)));
        if let Some((at, sent)) = is_edit {
            sent.waiting = None;
            let confirmed = sent.confirmed;
            return self.leave(at, confirmed);
        }
        if let Some((at, sent)) = self.sent(|sent| sent.id == id) {
            let shown = sent.shown;
            self.leave(at, shown);
        }
    }

    /// The message that is meant, and its block. That is not the first one while the text of a
    /// refused edit waits before it.
    fn sent(&mut self, is_meant: impl Fn(&Sent) -> bool) -> Option<(usize, &mut Sent)> {
        let blocks = self.blocks.iter_mut().enumerate();
        let mut sent = blocks.filter_map(|(at, block)| Some((at, block.sent.as_mut()?)));
        sent.find(|(_, sent)| is_meant(sent))
    }
}

#[cfg(test)]
mod random_tests;
#[cfg(test)]
mod tests;
