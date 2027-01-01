//! The running turn in the chat: what the backend does goes to the [`Writer`], and the writer's
//! messages go out. Each other message of the bridge lets it write first, so that the chat has the
//! order of what happened.

use std::collections::VecDeque;
use std::sync::{MutexGuard, PoisonError};

use push_bridge_control::PeekKind;
use push_sdk::{ClientMsgId, ConnectionState, ConversationId, SdkError};
use tokio::time::Instant;

use super::{Core, Turn};
use crate::backend::BackendEvent;
use crate::messenger::{Messenger, Place};
use crate::render::shown_line;
use crate::writer::{Moment, Outcome, Outlet, Step, Writer, step_of};

/// Characters of the activity label.
const ACTIVITY_LABEL: usize = 60;
const STOPPED: &str = "(stopped)";

/// A tool call that did not end yet. The activity shows it, and the chat has it once it is over: a
/// message that stands above newer ones cannot change any more.
pub(super) struct Running {
    id: String,
    label: String,
    activity: String,
    started: Instant,
}

impl Running {
    fn step(self, failed: bool, is_over: bool) -> Step {
        let took = self.started.elapsed();
        Step {
            label: self.label,
            failed,
            took: is_over.then_some(took),
        }
    }
}

impl Turn {
    /// The latest running tool as `<tool> <target>`, if a tool runs.
    pub(super) fn running_label(&self) -> Option<String> {
        let mut labels = self.tools.iter().rev().map(|tool| &tool.activity);
        labels.find(|label| !label.is_empty()).cloned()
    }
}

/// The owner's chat.
struct Chat<'core, M: Messenger>(&'core Core<M>);

impl<M: Messenger> Outlet for Chat<'_, M> {
    fn place(&self, id: ClientMsgId) -> Place {
        let outgoing = self.0.messenger.outgoing();
        outgoing.place(self.0.conversation, id)
    }

    fn send(&self, body: &str) -> Outcome {
        let sent = self.0.messenger.send_rich(self.0.conversation, body);
        outcome(self.0.posted(sent, body, PeekKind::Reply))
    }

    fn edit(&self, id: ClientMsgId, body: &str) -> Outcome {
        let conversation = self.0.conversation;
        let Some(edit) = self.0.messenger.edit_newest(conversation, id, body) else {
            return Outcome::Never;
        };
        match &edit {
            Ok(_) => {
                let time = self.0.clock.now_ms();
                self.0.control.record(|ring| ring.edited(time, id, body));
            }
            Err(error) => tracing::warn!(event = "edit_failed", code = error.code()),
        }
        outcome(edit)
    }
}

/// Only what breaks a rule is refused for good.
fn outcome(taken: Result<ClientMsgId, SdkError>) -> Outcome {
    match taken {
        Ok(id) => Outcome::Taken(id),
        Err(SdkError::Invalid(_)) => Outcome::Never,
        Err(_) => Outcome::Later,
    }
}

impl<M: Messenger> Core<M> {
    pub(super) fn writer(&self) -> MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends and changes what is due in the chat. What is on its way stays there through a new
    /// sign-in of the same agent.
    pub(super) fn write(&self) {
        self.write_all(false);
    }

    fn write_all(&self, is_last_call: bool) {
        let is_connected = |state| state == ConnectionState::Connected;
        let moment = Moment {
            now: Instant::now(),
            is_connected: self.connection.is_none_or(is_connected),
            is_near_limit: self.messenger.outgoing().is_near_limit(),
            is_last_call,
        };
        self.writer().write(&Chat(self), moment);
    }

    /// A message that is not recorded in the peek goes to `conversation` next. In the owner's chat
    /// it stands below all that the turn has so far.
    pub(super) fn write_above(&self, conversation: ConversationId) {
        if conversation == self.conversation {
            self.write_all(true);
        }
    }

    /// Sends `body` to the owner's chat, below all that the turn has so far. A card, a note
    /// or an answer of the bridge.
    pub(super) fn post(&self, body: &str, kind: PeekKind) -> Result<ClientMsgId, SdkError> {
        self.write_all(true);
        let sent = self.messenger.send_rich(self.conversation, body);
        self.posted(sent, body, kind)
    }

    fn posted(
        &self,
        sent: Result<ClientMsgId, SdkError>,
        body: &str,
        kind: PeekKind,
    ) -> Result<ClientMsgId, SdkError> {
        match &sent {
            Ok(id) => {
                let (time, id) = (self.clock.now_ms(), Some(*id));
                self.control.record(|ring| ring.sent(time, id, body, kind));
            }
            Err(error) => tracing::warn!(event = "send_failed", code = error.code()),
        }
        sent
    }

    /// What the backend writes, thinks and does in the running turn.
    pub(super) fn on_output(&mut self, event: BackendEvent) {
        let now = Instant::now();
        if !matches!(event, BackendEvent::TextEnded) {
            self.turn();
        }
        match event {
            BackendEvent::ThinkingDelta(delta) => self.writer().thinking(&delta),
            BackendEvent::TextDelta(delta) => {
                self.writer().text(&delta, now);
                self.speak_delta(&delta);
            }
            BackendEvent::TextEnded => {
                self.writer().end_text();
                // The next text is another sentence.
                self.speak_delta("\n\n");
            }
            BackendEvent::ToolStarted {
                id,
                tool,
                target,
                task,
            } => self.tool_started(id, (&tool, target), task.as_deref()),
            BackendEvent::ToolFinished { id, failed } => self.tool_finished(&id, failed),
            _ => {}
        }
        self.write();
        self.show_background();
    }

    /// What happened in the background comes when the text that runs is complete: it cuts no
    /// sentence.
    pub(super) fn in_background(&mut self, event: BackendEvent) {
        self.writer().in_background(event);
        self.show_background();
    }

    fn show_background(&mut self) {
        let events = self.writer().take_background(false);
        self.show_in_order(events);
    }

    /// Shows all that waits, also while a text runs: what comes next must not pass it.
    pub(super) fn show_waiting(&mut self) {
        let events = self.writer().take_background(true);
        self.show_in_order(events);
    }

    /// What cannot be stored now waits, and with it all that follows.
    fn show_in_order(&mut self, mut events: VecDeque<BackendEvent>) {
        while let Some(event) = events.front() {
            if !self.show_event(event) {
                return self.writer().put_back(events);
            }
            events.pop_front();
        }
    }

    /// The agent wants the owner now. What waits comes first.
    pub(super) async fn urgent_message(&mut self, event: BackendEvent) {
        let BackendEvent::AgentMessage {
            cursor,
            label,
            text,
            ..
        } = &event
        else {
            return;
        };
        let is_new = !self.is_shown(*cursor);
        let (label, text) = (label.clone(), text.clone());
        self.writer().in_background(event);
        self.show_waiting();
        if is_new {
            self.call_owner_urgent(&label, &text).await;
        }
    }

    /// Writes what is due now, and then tells of work that ended.
    pub(super) fn write_due(&mut self) {
        self.write();
        self.show_background();
        self.tell_finished();
    }

    fn tool_started(&mut self, id: String, (tool, target): (&str, String), task: Option<&str>) {
        let target = self.tool_target(tool, target);
        self.writer().end_text();
        let running = Running {
            id,
            label: step_of(tool, &target, task),
            activity: shown_line(&format!("{tool} {target}"), ACTIVITY_LABEL),
            started: Instant::now(),
        };
        self.turn().tools.push(running);
    }

    fn tool_finished(&mut self, id: &str, failed: bool) {
        let tools = &mut self.turn().tools;
        if let Some(at) = tools.iter().rposition(|tool| tool.id == id) {
            let step = tools.remove(at).step(failed, true);
            self.writer().step(step);
        }
    }

    /// The running turn; output outside a turn starts one.
    pub(super) fn turn(&mut self) -> &mut Turn {
        self.turn.get_or_insert_with(Turn::default)
    }

    /// The running turn is over, and what it still had to say goes out. A tool that runs did not
    /// end, so it failed. `false`: no turn ran.
    pub(super) fn close_turn(&mut self, is_stopped: bool) -> bool {
        let Some(turn) = self.turn.take() else {
            return false;
        };
        let now = Instant::now();
        let mut writer = self.writer();
        writer.end_text();
        for tool in turn.tools {
            writer.step(tool.step(true, false));
        }
        if is_stopped {
            writer.say(STOPPED, now);
        }
        writer.finish(now);
        drop(writer);
        self.write();
        self.show_background();
        true
    }

    /// The text so far is complete: what follows needs it whole.
    pub(super) fn end_text(&mut self) {
        self.writer().end_text();
        self.show_background();
    }

    /// The server has the message `id`, or its last edit.
    pub(super) fn is_written(&self, id: ClientMsgId, is_edit: bool) {
        if is_edit {
            self.writer().is_edited(id);
        } else {
            self.writer().is_sent(id);
        }
        self.write();
    }

    /// The server refused the message or the edit `id` for good.
    pub(super) fn is_not_written(&self, id: ClientMsgId) {
        self.writer().is_refused(id);
        self.write();
    }
}
