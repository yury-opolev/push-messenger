//! One message of a turn: a stretch of text, or steps in a row.

use std::time::Duration;

use push_sdk::ClientMsgId;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Moment;
use crate::mask::{cap, mask};
use crate::messenger::Place;
use crate::render::passage::Passage;
use crate::render::{
    MAX_STEPS, STEP_LABEL, THINKING_TAIL, clean, duration, reply_body, reply_body_in,
};
use crate::render::{shown_line, step_count};

/// Characters of a subagent's task in a step label.
const TASK_PREFIX: usize = 30;

/// A tool call that is over.
#[derive(Clone)]
pub(crate) struct Step {
    pub(crate) label: String,
    pub(crate) failed: bool,
    /// How long it took; `None`: it did not end by itself.
    pub(crate) took: Option<Duration>,
}

/// The label of a step: `<tool> <target>`, for a subagent after its task.
pub(crate) fn step_of(tool: &str, target: &str, task: Option<&str>) -> String {
    let call = shown_line(&format!("{tool} {target}"), STEP_LABEL);
    match task.map(|task| shown_line(task, TASK_PREFIX)) {
        Some(task) if !task.is_empty() => cap(&format!("{task}: {call}"), STEP_LABEL),
        _ => call,
    }
}

impl Step {
    fn item(&self) -> Value {
        let status = if self.failed { "failed" } else { "done" };
        let mut item = json!({"label": self.label, "status": status});
        if let Some(took) = self.took {
            item["detail"] = json!(duration(took));
        }
        item
    }
}

#[derive(Clone)]
pub(super) enum Content {
    Text(Passage),
    Steps(Vec<Step>),
}

impl Content {
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Steps(steps) => steps.len(),
        }
    }

    pub(super) fn is_blank(&self, end: usize) -> bool {
        match self {
            Self::Text(text) => text.is_blank(end),
            Self::Steps(_) => end == 0,
        }
    }

    /// Ends after `end`, and gives the rest. `is_interrupted`: not the text chose the place.
    fn split(&mut self, end: usize, is_interrupted: bool) -> Self {
        let end = end.min(self.len());
        match self {
            Self::Text(text) if is_interrupted => Self::Text(text.interrupt(end)),
            Self::Text(text) => Self::Text(text.split_off(end)),
            Self::Steps(steps) => Self::Steps(steps.split_off(end)),
        }
    }

    /// Where its first message ends, when `end` is too much for one.
    pub(super) fn page_end(&self, end: usize) -> Option<usize> {
        match self {
            Self::Text(text) => text.page_end(end),
            Self::Steps(_) => (end > MAX_STEPS).then_some(MAX_STEPS),
        }
    }
}

/// What was sent and the server did not say yet that it has it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Waiting {
    Send,
    Edit(ClientMsgId),
}

/// What to do with a message whose block has more than it shows.
pub(super) enum Next {
    Wait,
    Edit,
    /// It stays as it is, and the rest is a new message.
    Leave,
}

/// The message of a block.
pub(super) struct Sent {
    pub(super) id: ClientMsgId,
    /// How much of the block it shows.
    pub(super) shown: usize,
    /// That is a whole page: nothing is added to it.
    is_full: bool,
    /// How much of it the server has without the edit on its way.
    pub(super) confirmed: usize,
    pub(super) waiting: Option<Waiting>,
}

impl Sent {
    pub(super) fn new(id: ClientMsgId, shown: usize, is_full: bool) -> Self {
        Self {
            id,
            shown,
            is_full,
            confirmed: shown,
            waiting: Some(Waiting::Send),
        }
    }

    /// At most one edit is on its way, and none without a connection: it could land above a message
    /// that came meanwhile. A message that the server does not have yet takes it along.
    pub(super) fn next(&self, place: Place, moment: Moment) -> Next {
        let is_edited = matches!(self.waiting, Some(Waiting::Edit(_)));
        let is_out_of_reach = !moment.is_connected && self.waiting.is_none();
        match (place, moment.is_last_call) {
            (Place::Passed, _) | (Place::Unknown, true) => Next::Leave,
            (Place::Newest, true) if is_edited || is_out_of_reach => Next::Leave,
            (Place::Newest, true) => Next::Edit,
            (Place::Newest, false) if moment.is_connected && !is_edited => Next::Edit,
            (Place::Newest | Place::Unknown, false) => Next::Wait,
        }
    }

    pub(super) fn edited(&mut self, edit: ClientMsgId, shown: usize, is_full: bool) {
        self.shown = shown;
        self.is_full = is_full;
        self.waiting = Some(Waiting::Edit(edit));
    }

    /// The rest goes to the next page. Until the server has the break, this message can still have
    /// what stood there before.
    pub(super) fn is_page_complete(&self) -> bool {
        self.is_full && !matches!(self.waiting, Some(Waiting::Edit(_)))
    }

    pub(super) fn confirm(&mut self, is_it: impl FnOnce(Waiting) -> bool) {
        if self.waiting.is_some_and(is_it) {
            self.waiting = None;
            self.confirmed = self.shown;
        }
    }
}

/// A message of the chat, or what will be one.
pub(super) struct Block {
    pub(super) content: Content,
    thinking: String,
    /// Nothing is added to it any more.
    pub(super) is_closed: bool,
    pub(super) sent: Option<Sent>,
}

impl Block {
    pub(super) fn new(content: Content, thinking: String) -> Self {
        Self {
            content,
            thinking,
            is_closed: false,
            sent: None,
        }
    }

    /// How much of it can be shown now, at least `from`.
    pub(super) fn end(&self, from: usize, now: Instant) -> usize {
        match &self.content {
            Content::Text(text) if !self.is_closed => text.readable(from, now),
            content => content.len(),
        }
    }

    /// A text that only just began: one write is enough for a short one.
    pub(super) fn may_end_soon(&self, now: Instant) -> bool {
        match &self.content {
            Content::Text(text) => !self.is_closed && !text.is_slow(now),
            Content::Steps(_) => false,
        }
    }

    /// Where its message ends when it is to show `end` characters or steps, and whether it is full
    /// then.
    pub(super) fn page(&self, end: usize) -> (usize, bool) {
        let page_end = self.content.page_end(end);
        page_end.map_or((end, false), |at| (at, true))
    }

    /// A message of its own with what stands between `from` and `to`.
    pub(super) fn part(&self, from: usize, to: usize) -> Self {
        let mut content = self.content.clone();
        content.split(to, true);
        let mut part = Self::new(content.split(from, true), String::new());
        part.is_closed = true;
        part
    }

    /// Its message with its first `end` characters or steps.
    pub(super) fn body(&self, end: usize) -> String {
        let all: Vec<char> = mask(&clean(&self.thinking, true)).chars().collect();
        let tail = all.len().saturating_sub(THINKING_TAIL);
        let thinking: String = all[tail..].iter().collect();
        let thinking = Some(thinking.as_str()).filter(|thinking| !thinking.trim().is_empty());
        match &self.content {
            Content::Text(text) => reply_body_in(None, &text.words(end), thinking, &[]),
            Content::Steps(steps) => {
                let steps = &steps[..end];
                let failed = steps.iter().filter(|step| step.failed).count();
                let items: Vec<Value> = steps.iter().map(Step::item).collect();
                let text = step_count(steps.len(), failed);
                reply_body(None, &text, thinking, &items)
            }
        }
    }

    /// Ends after `end` characters or steps; the rest becomes a block of its own. `is_interrupted`:
    /// not the text chose the place.
    pub(super) fn split(&mut self, end: usize, is_interrupted: bool) -> Self {
        let content = self.content.split(end, is_interrupted);
        let is_closed = std::mem::replace(&mut self.is_closed, true);
        // Nothing was shown: the thinking was not either.
        let thinking = match end {
            0 => std::mem::take(&mut self.thinking),
            _ => String::new(),
        };
        Self {
            content,
            thinking,
            is_closed,
            sent: None,
        }
    }
}
