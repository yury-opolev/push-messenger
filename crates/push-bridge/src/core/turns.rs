//! Backend events: turns as replies, background messages and tasks, and the backend's
//! lifecycle (start, exit, restart with backoff).

use std::path::PathBuf;

use push_bridge_control::PeekKind;
use push_sdk::SdkError;
use tokio::time::Instant;

use super::upgrade::lost_sentence;
use super::{Core, folder_key};
use crate::backend::{
    BackendError, BackendEvent, Capability, ErrorKind, PermissionMode, StartOptions, Started,
    TaskStatus, TurnSource,
};
use crate::backoff::RESET_AFTER;
use crate::folders;
use crate::mask::masked_line;
use crate::messenger::Messenger;
use crate::render::{STEP_LABEL, formatted_bodies, shown_line};

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod joint_tests;
pub(super) mod work;
#[cfg(test)]
mod work_tests;

/// Characters of a background task's report shown in its reply.
const REPORT_LINE: usize = 200;

/// Whether a background message is in the chat.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Now,
    Before,
    /// It cannot be stored now.
    Later,
}

impl<M: Messenger> Core<M> {
    pub(super) async fn on_backend(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::TurnStarted { source } => {
                self.begin_turn(source).await;
                self.speech_turn_started();
            }
            event @ (BackendEvent::ThinkingDelta(_)
            | BackendEvent::TextDelta(_)
            | BackendEvent::TextEnded
            | BackendEvent::ToolStarted { .. }
            | BackendEvent::ToolFinished { .. }) => self.on_output(event),
            BackendEvent::Request(request) => self.open_request(request).await,
            event @ BackendEvent::AgentMessage { urgent: false, .. } => self.in_background(event),
            event @ BackendEvent::AgentMessage { .. } => self.urgent_message(event).await,
            BackendEvent::TaskStarted { id, background, .. } => {
                tracing::debug!(event = "task_started", background);
                self.task_started(id);
            }
            BackendEvent::TaskCompleted {
                ref id, background, ..
            } => {
                self.task_ended(id);
                if background {
                    self.in_background(event);
                }
            }
            BackendEvent::Error(message) => self.backend_error(&message),
            event @ (BackendEvent::Note(_) | BackendEvent::ApprovalsChanged { .. }) => {
                self.on_window(event);
            }
            BackendEvent::TurnEnded { interrupted } => {
                self.speech_turn_ended();
                self.end_turn(interrupted).await;
            }
            BackendEvent::Exited { .. } => self.exited().await,
            BackendEvent::Action(request) => self.start_action(request).await,
            event => self.on_contact_event(event).await,
        }
    }

    /// Shows what happened in the background. `false`: that cannot be stored now.
    pub(super) fn show_event(&self, event: &BackendEvent) -> bool {
        match event {
            BackendEvent::AgentMessage {
                cursor,
                label,
                text,
                ..
            } => match self.agent_message(*cursor, label, text) {
                Shown::Now => self.speak_agent_message(label, text),
                Shown::Before => {}
                Shown::Later => return false,
            },
            BackendEvent::TaskCompleted {
                description,
                status,
                report,
                ..
            } => self.task_completed(description, *status, report.as_deref()),
            _ => {}
        }
        true
    }

    async fn begin_turn(&mut self, source: TurnSource) {
        tracing::info!(event = "turn_started", source = ?source);
        self.close_turn(false);
        self.work.turn_started(Instant::now());
        self.report_turn_started(source);
        if source == TurnSource::Prompt {
            self.prompted_turn_started();
        }
        self.turn();
        self.update_activity(false).await;
    }

    async fn end_turn(&mut self, interrupted: bool) {
        tracing::info!(event = "turn_ended", interrupted);
        self.approvals.turn_ended();
        self.turn_of_work_ended(interrupted);
        self.turn_is_over();
        self.close_turn(interrupted);
        if interrupted {
            self.close_backend_requests("Declined: the turn was stopped.");
        }
        self.report_turn_ended(interrupted);
        self.update_activity(false).await;
        if std::mem::take(&mut self.new_after_turn) {
            self.new_session().await;
        }
        self.send_queued();
        self.release_when_idle().await;
    }

    /// What a step shows of a tool's target: send_image's or send_file's path only when it is inside
    /// the roots, else `[outside roots]`.
    pub(super) fn tool_target(&self, tool: &str, target: String) -> String {
        let sends = |name: &str| {
            tool == name
                || tool.ends_with(&format!("__{name}"))
                || tool.ends_with(&format!(".{name}"))
        };
        if !(sends("send_image") || sends("send_file"))
            || target.is_empty()
            || crate::images::inside_roots(&target, &self.folder, &self.options.roots).is_some()
        {
            return target;
        }
        "[outside roots]".to_owned()
    }

    /// The owner's texts that waited for the turn (or a slot-holding command) to end, as
    /// one prompt; while paused they wait for the backend to be back.
    pub(super) fn send_queued(&mut self) {
        if self.pause.is_none()
            && self.turn.is_none()
            && self.slot_commands == 0
            && !self.queued.is_empty()
        {
            let queued = std::mem::take(&mut self.queued);
            self.prompt(super::images::merged(queued), 0);
        }
    }

    pub(super) fn is_shown(&self, cursor: u64) -> bool {
        let shown = self.state.get().agent_message_cursor;
        shown.is_some_and(|shown| cursor <= shown)
    }

    /// A background message: its own reply titled with its label, shown once. Its cursor is saved
    /// only then, and never before what waits with a lower one is shown.
    fn agent_message(&self, cursor: u64, label: &str, text: &str) -> Shown {
        if self.is_shown(cursor) {
            return Shown::Before;
        }
        tracing::info!(event = "agent_message", cursor);
        for (page, body) in formatted_bodies(Some(label), text, self.format)
            .iter()
            .enumerate()
        {
            let sent = self.post(body, PeekKind::Reply);
            if page == 0 && matches!(sent, Err(ref error) if !matches!(error, SdkError::Invalid(_)))
            {
                return Shown::Later;
            }
        }
        self.save(|state| state.agent_message_cursor = Some(cursor));
        Shown::Now
    }

    /// Background messages the bridge missed (after a reconnect or a restart against the
    /// same engine).
    pub(super) async fn fetch_pending(&mut self) {
        if !self.has(Capability::AgentMessages) || self.running_since.is_none() {
            return;
        }
        let after = self.state.get().agent_message_cursor;
        match self
            .backend
            .pending_messages(after, self.engine_instance.as_deref())
            .await
        {
            Ok(pending) => {
                tracing::info!(
                    event = "pending_messages",
                    count = pending.messages.len(),
                    lost = pending.lost
                );
                for (cursor, label, text) in pending.messages {
                    self.missed_message(cursor, label, text);
                }
                if pending.lost {
                    self.reply("Some background messages were lost.");
                }
            }
            Err(error) => tracing::warn!(
                event = "pending_messages_failed",
                code = error.code.as_str()
            ),
        }
    }

    /// A missed message waits like a new one, when something waits.
    fn missed_message(&self, cursor: u64, label: String, text: String) {
        let is_waiting = self.writer().has_background_to_wait();
        if !is_waiting && self.agent_message(cursor, &label, &text) != Shown::Later {
            return;
        }
        self.writer().in_background(BackendEvent::AgentMessage {
            cursor,
            label,
            text,
            urgent: false,
        });
    }

    /// A background task finished: a message of its own.
    fn task_completed(&self, description: &str, status: TaskStatus, report: Option<&str>) {
        let word = match status {
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Stopped => "stopped",
        };
        let task = shown_line(description, STEP_LABEL);
        let mut text = format!("Task {task} {word}.");
        let first = report.and_then(|report| report.lines().find(|line| !line.trim().is_empty()));
        if let Some(line) = first {
            text.push('\n');
            text.push_str(&masked_line(line, REPORT_LINE));
        }
        self.reply(&text);
    }

    /// The first start: the stored folder (while still allowed) and its session.
    pub(super) async fn boot(&mut self) {
        let roots = &self.options.roots;
        let default = &self.options.default_folder;
        let allowed =
            |folder: &PathBuf| folders::resolve(&folder.to_string_lossy(), default, roots);
        let folder = self
            .state
            .get()
            .folder
            .and_then(|folder| allowed(&folder).ok())
            .or_else(|| allowed(default).ok())
            .unwrap_or_else(|| default.clone());
        self.folder = folder;
        let _ = self.start_or_retry(None).await;
    }

    /// The restart timer fired.
    pub(super) async fn restart(&mut self) {
        self.restart_at = None;
        let announce = self.announce_restart.then_some("restarted");
        let _ = self.start_or_retry(announce).await;
    }

    /// Starts the current folder's stored session; on failure, retries with backoff
    /// (or waits for the backend's program, see [`Self::retry_start`]). With `announce`,
    /// a success says how the backend came back ("<name> <announce>.") and what that
    /// lost.
    pub(super) async fn start_or_retry(
        &mut self,
        announce: Option<&str>,
    ) -> Result<(), BackendError> {
        let stored = self.stored_session(&self.folder.clone());
        let folder = self.folder.clone();
        let restore = self.restore_next;
        match self
            .start_session(folder.clone(), stored, self.approvals.mode, true, restore)
            .await
        {
            Ok(started) => {
                let was_failing = std::mem::take(&mut self.start_failing);
                self.announce_restart = false;
                if let Some(resume) = self.pending_resume.take() {
                    self.back_after_pause(folder, started, resume).await;
                } else {
                    self.adopt(folder, started).await;
                    if let Some(how) = announce {
                        self.reply(&self.restarted_note(how));
                    } else if was_failing {
                        self.reply(&format!("{} started.", self.name));
                    }
                }
                self.warn_in_bypass();
                self.send_queued();
                Ok(())
            }
            Err(error) => {
                self.retry_start(&error, announce);
                Err(error)
            }
        }
    }

    /// A start failed: it is said once and retried after the backoff; when the
    /// backend's program is missing or in use, the bridge waits for it instead (a
    /// pause, see [`super::upgrade`]).
    pub(super) fn retry_start(&mut self, error: &BackendError, announce: Option<&str>) {
        tracing::warn!(event = "backend_start_failed", code = error.code.as_str());
        self.report_error(error);
        let first = !std::mem::replace(&mut self.start_failing, true);
        if self.program_unusable() {
            if first {
                self.reply(&self.program_unusable_note());
            }
            self.wait_for_program();
            return;
        }
        if first {
            self.reply(&format!("{error}; retrying."));
        }
        self.announce_restart = announce.is_some();
        self.schedule_restart();
    }

    /// "(<name> stopped and its program is missing or in use; waiting for it to come
    /// back)".
    fn program_unusable_note(&self) -> String {
        format!(
            "({} stopped and its program is missing or in use; waiting for it to come back)",
            self.name
        )
    }

    /// What a restart without a restore loses, by the backend's capabilities.
    pub(super) fn lost_items(&self) -> Vec<&'static str> {
        let mut lost = Vec::new();
        if self.has(Capability::AgentMessages) {
            lost.push("undelivered background messages");
        }
        if self.has(Capability::Schedules) {
            lost.push("in-memory schedules");
        }
        lost
    }

    /// "<name> <how>." (such as "restarted") and what the restart lost.
    fn restarted_note(&self, how: &str) -> String {
        let mut note = format!("{} {how}.", self.name);
        if let Some(lost) = lost_sentence(&self.lost_items()) {
            note.push(' ');
            note.push_str(&lost);
        }
        note
    }

    pub(super) fn schedule_restart(&mut self) {
        let delay = self.backoff.next_delay();
        tracing::info!(
            event = "backend_restart_scheduled",
            delay_ms = delay.as_millis() as u64
        );
        self.restart_at = Some(Instant::now() + delay);
    }

    /// The backend stopped: the reply says so, its cards close, and it restarts after
    /// the backoff, or, when its program is missing or in use, once that is back.
    /// While draining for a pause it counts as released.
    async fn exited(&mut self) {
        tracing::warn!(event = "backend_exited");
        self.trail_exited();
        if self.pause.is_some() {
            return self.exited_while_paused().await;
        }
        let declined = format!("Declined: {} stopped.", self.name);
        if self.program_unusable() {
            self.backend_gone(&self.program_unusable_note(), &declined);
            self.wait_for_program();
            self.update_activity(false).await;
            return;
        }
        let note = format!("({} stopped; restarting)", self.name);
        self.backend_gone(&note, &declined);
        let now = Instant::now();
        if self
            .running_since
            .take()
            .is_some_and(|since| now.saturating_duration_since(since) >= RESET_AFTER)
        {
            self.backoff.reset();
        }
        self.announce_restart = true;
        self.schedule_restart();
        self.update_activity(false).await;
    }

    /// The backend is gone (it stopped, or is restarted): the running turn ends with
    /// `note` below it, its requests are declined saying `declined`, and
    /// a `/new` that waited for the turn makes the next start a new session.
    pub(super) fn backend_gone(&mut self, note: &str, declined: &str) {
        self.cut_turn(note);
        self.backend_requests_gone(declined);
    }

    /// Ends the running turn and says `note` below it. Whether one ran.
    pub(super) fn cut_turn(&mut self, note: &str) -> bool {
        self.prompted_turn_ended();
        self.work.forget();
        let has_run = self.close_turn(false);
        self.reply(note);
        if has_run {
            self.trail_turn_cut();
            self.report_turn_ended(true);
        }
        has_run
    }

    /// The backend's requests are declined saying `declined`, its tasks are gone, and a
    /// `/new` that waited for the turn makes the next start a new session.
    pub(super) fn backend_requests_gone(&mut self, declined: &str) {
        self.close_backend_requests(declined);
        self.work.stop();
        self.approvals.process_gone();
        if std::mem::take(&mut self.new_after_turn) {
            // The `/new` that waited for the turn: the restart starts the new session.
            let key = folder_key(&self.folder);
            self.save(|state| {
                state.sessions.remove(&key);
            });
            self.approvals.mode = self.options.default_mode;
        }
    }

    pub(super) fn stored_session(&self, folder: &std::path::Path) -> Option<String> {
        self.state.get().sessions.get(&folder_key(folder)).cloned()
    }

    /// Starts `session` in `folder`; with `fall_back`, an unknown session starts a new
    /// one (ids never move between folders). With `restore`, the backend restores the
    /// state it saved before a planned restart.
    pub(super) async fn start_session(
        &self,
        folder: PathBuf,
        session: Option<String>,
        mode: PermissionMode,
        fall_back: bool,
        restore: bool,
    ) -> Result<Started, BackendError> {
        let options = StartOptions {
            folder,
            session,
            permission_mode: mode,
            restore,
            recorded: self.start_recorded(),
        };
        match self.backend.start(options.clone()).await {
            Err(error)
                if fall_back
                    && error.kind == ErrorKind::SessionNotFound
                    && options.session.is_some() =>
            {
                tracing::info!(event = "session_not_found");
                self.backend
                    .start(StartOptions {
                        session: None,
                        ..options
                    })
                    .await
            }
            result => result,
        }
    }

    /// Takes a started session as current and stores it; fetches missed background
    /// messages when the engine is the same as before, else starts their cursor over.
    /// A pending restart and the carry of a failed resume are dropped.
    pub(super) async fn adopt(&mut self, folder: PathBuf, started: Started) {
        tracing::info!(event = "session_started");
        self.approvals_after_start(&started);
        let previous = self.state.get().engine_instance;
        let same_engine = started.engine_instance.is_some() && previous == started.engine_instance;
        let key = folder_key(&folder);
        let id = started.session_id.clone();
        let engine = started.engine_instance.clone();
        let is_new = match &self.session {
            Some(session) => *session != id,
            None => self.state.get().sessions.get(&key) != Some(&id),
        };
        let now = self.clock.now_ms();
        self.contacts.sends.session_started(is_new, now);
        self.save(|state| {
            state.folder = Some(folder.clone());
            state.sessions.insert(key, id);
            if !same_engine {
                state.engine_instance = engine;
                state.agent_message_cursor = None;
            }
        });
        self.folder = folder;
        self.session = Some(started.session_id);
        self.note_outsiders();
        self.engine_instance = started.engine_instance;
        self.version = started.version;
        self.trail_backend();
        self.running_since = Some(Instant::now());
        self.work.stop();
        self.restore_next = false;
        // A session runs again: a pending retry (and the upgrade it would announce) is
        // obsolete. The start meant to finish that upgrade took the carry already.
        self.pending_resume = None;
        self.restart_at = None;
        self.start_failing = false;
        if same_engine {
            self.fetch_pending().await;
        }
    }
}
