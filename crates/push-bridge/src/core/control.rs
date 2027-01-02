//! The owner's commands: the core's own (`/new`, `/cd`, `/stop`, `/status`, `/help`,
//! `/mode bypass`, `/resume`) and the ones the backend runs; and the control channel's
//! actions (`restart_backend`, `reconnect`, `shutdown`, and `pause_backend` /
//! `resume_backend`, see [`super::upgrade`]).

use std::path::Path;

use push_sdk::ConnectionState;
use serde_json::json;
use tokio::sync::oneshot;

use super::{Core, Flow, Internal};
use crate::backend::{
    BackendCommand, BackendError, Capability, CommandReply, ErrorKind, PermissionMode,
};
use crate::commands::{self, Command};
use crate::control::{Action, ControlCall, Reply, error};
use crate::folders;
use crate::messenger::Messenger;

pub(super) mod approvals;

use approvals::ContactTexts;

const WAIT: &str = "Wait until the turn ends.";

/// Commands that keep the agent busy without a turn: a prompt meanwhile meets a busy
/// agent.
fn holds_slot(command: &BackendCommand) -> bool {
    matches!(command, BackendCommand::Compact | BackendCommand::Fork)
}

/// The capability a command needs, when it needs one.
fn needs(command: &Command) -> Option<Capability> {
    Some(match command {
        Command::Compact => Capability::Compact,
        Command::Model(_) => Capability::Models,
        Command::Effort(_) => Capability::Effort,
        Command::Mode(_) => Capability::PermissionModes,
        Command::Goal(_) => Capability::Goal,
        Command::New | Command::Cd(_) | Command::Sessions | Command::Resume(_) => {
            Capability::Sessions
        }
        Command::Fork => Capability::Fork,
        Command::Tasks | Command::TaskStop(_) => Capability::Tasks,
        Command::Btw(_) => Capability::AskAside,
        Command::ScheduleList | Command::ScheduleAdd { .. } | Command::ScheduleRemove(_) => {
            Capability::Schedules
        }
        Command::Skills => Capability::Skills,
        _ => return None,
    })
}

/// What the owner reads after a command: the backend's words, or "Done.".
fn text_or_done(text: &str) -> &str {
    if text.trim().is_empty() {
        "Done."
    } else {
        text
    }
}

/// Sends an action's result to its caller (who may have gone).
fn answer(reply: oneshot::Sender<Reply>, result: Reply) {
    let _ = reply.send(result);
}

impl<M: Messenger> Core<M> {
    /// A control-channel action. Each one answers its `reply` (now or, for a later
    /// action, once done); `shutdown` stops the run.
    pub(super) async fn on_control(&mut self, call: ControlCall) -> Flow {
        let ControlCall { action, reply } = call;
        tracing::info!(event = "control_action", action = action.name());
        match action {
            Action::RestartBackend if self.pause.is_some() => answer(
                reply,
                Err(error(
                    "paused",
                    format!("{} is paused for an upgrade: resume it instead", self.name),
                )),
            ),
            Action::RestartBackend => {
                let result = self.restart_by_owner().await;
                answer(reply, result);
            }
            Action::Reconnect => {
                let result = self.reconnect().await;
                answer(reply, result);
            }
            Action::Shutdown => {
                answer(reply, Ok(json!({"stopping": true})));
                return Flow::Stop;
            }
            Action::Pause(params) => self.pause_backend(params, reply).await,
            Action::Resume => self.resume_backend(reply).await,
            Action::Mute(muted) => {
                let result = self.mute_call(muted);
                answer(reply, result);
            }
            Action::Hangup => {
                let result = self.hang_up_call();
                answer(reply, result);
                self.update_activity(false).await;
            }
        }
        Flow::Continue
    }

    /// The owner restarts the backend: what runs is ended and declined, the backend is
    /// stopped and started again at once (no backoff); the messenger is untouched.
    async fn restart_by_owner(&mut self) -> Reply {
        tracing::info!(event = "backend_restart_by_owner");
        let note = format!("({} is restarting: the owner asked)", self.name);
        self.backend_gone(&note, &format!("Declined: {} restarted.", self.name));
        self.backend.stop().await;
        self.running_since = None;
        self.restart_at = None;
        self.announce_restart = false;
        self.publish();
        match self.start_or_retry(Some("restarted by the owner")).await {
            Ok(()) => Ok(json!({"restarted": true})),
            Err(failure) => Err(error(
                "start_failed",
                format!("{} failed ({})", failure.method, failure.code),
            )),
        }
    }

    /// Signs the messenger in again and reconnects; the backend is untouched. The next
    /// `Connected` counts as a reconnect (activity sent again, missed messages fetched).
    async fn reconnect(&mut self) -> Reply {
        tracing::info!(event = "messenger_reconnect");
        match self.messenger.reconnect().await {
            Ok(()) => {
                self.connection = Some(ConnectionState::Connecting);
                Ok(json!({"reconnected": true}))
            }
            Err(failure) => {
                tracing::warn!(event = "messenger_reconnect_failed", code = failure.code());
                Err(error(
                    failure.code(),
                    format!("signing in again failed ({})", failure.code()),
                ))
            }
        }
    }

    /// In an attached session: what would end or replace it, and what only its window can do.
    pub(super) fn is_for_the_terminal(&self, command: &Command) -> bool {
        self.backend.is_attached()
            && match command {
                Command::Passthrough(text) => {
                    let word = text.split_whitespace().next().unwrap_or_default();
                    ["/restart", "/clear", "/rewind", "/exit", "/quit"].contains(&word)
                }
                _ => needs(command).is_some_and(|capability| !self.has(capability)),
            }
    }

    pub(super) async fn command(&mut self, command: Command) {
        if !self.allowed_while_paused(&command) {
            return;
        }
        if let Some(capability) = needs(&command)
            && !self.has(capability)
        {
            self.reply(&format!("Not supported by {}.", self.name));
            return;
        }
        let busy = self.turn.is_some();
        match command {
            Command::New if busy => {
                self.new_after_turn = true;
                let _ = self.interrupt().await;
            }
            Command::New => self.new_session().await,
            Command::Cd(_) | Command::Resume(_) | Command::Compact | Command::Fork if busy => {
                self.reply(WAIT);
            }
            Command::Cd(path) => self.change_folder(&path).await,
            Command::Resume(id) => self.resume(&id).await,
            Command::Stop => self.stop_work().await,
            Command::Status => self.status().await,
            Command::Help => {
                let mut help = commands::help(|capability| self.has(capability));
                if let Some(more) = self.backend.help() {
                    help.push('\n');
                    help.push_str(more);
                }
                self.reply(&format!("{help}\n\n{}", commands::OWNER_NOTE));
            }
            Command::Mode(mode) if mode == "bypass" => self.bypass_asked().await,
            Command::Mode(mode) => match PermissionMode::parse(&mode) {
                Some(mode) => self.command_in_background(BackendCommand::SetPermissionMode(mode)),
                None => self.reply("Usage: /mode <default|acceptEdits|plan|bypass>"),
            },
            Command::Passthrough(text) => self.send_to_agent(text).await,
            Command::Usage(usage) => self.reply(&format!("Usage: {usage}")),
            Command::Compact => self.command_in_background(BackendCommand::Compact),
            Command::Model(None) => self.command_in_background(BackendCommand::Models),
            Command::Model(Some(model)) => {
                self.command_in_background(BackendCommand::SetModel(model));
            }
            Command::Effort(effort) => {
                self.command_in_background(BackendCommand::SetEffort(effort))
            }
            Command::Goal(goal) => {
                self.set_goal(goal);
            }
            Command::Sessions => self.command_in_background(BackendCommand::ListSessions),
            Command::Fork => self.command_in_background(BackendCommand::Fork),
            Command::Tasks => self.command_in_background(BackendCommand::ListTasks),
            Command::TaskStop(id) => self.command_in_background(BackendCommand::StopTask(id)),
            Command::Btw(question) => {
                self.command_in_background(BackendCommand::AskAside(question));
            }
            Command::ScheduleList => self.command_in_background(BackendCommand::ScheduleList),
            Command::ScheduleAdd { when, prompt } => {
                self.command_in_background(BackendCommand::ScheduleAdd { when, prompt });
            }
            Command::ScheduleRemove(id) => {
                self.command_in_background(BackendCommand::ScheduleRemove(id));
            }
            Command::Skills => self.command_in_background(BackendCommand::Skills),
        }
    }

    /// Runs a backend command without waiting for it; its reply comes as
    /// [`Internal::Commanded`].
    pub(super) fn command_in_background(&mut self, command: BackendCommand) {
        if holds_slot(&command) {
            self.slot_commands += 1;
        }
        self.approvals.sent(&command);
        let backend = self.backend.clone();
        let internal = self.internal.clone();
        let folder = self.folder.clone();
        let session = self.session.clone();
        tokio::spawn(async move {
            let result = backend.command(command.clone()).await;
            let _ = internal.send(Internal::Commanded {
                command,
                folder,
                session,
                result,
            });
        });
    }

    /// A backend command's reply; `folder` and `session` are where it ran.
    pub(super) fn commanded(
        &mut self,
        command: BackendCommand,
        folder: &Path,
        session: Option<&str>,
        result: Result<CommandReply, BackendError>,
    ) {
        if holds_slot(&command) {
            self.slot_commands = self.slot_commands.saturating_sub(1);
        }
        let outdated = folder != self.folder || session != self.session.as_deref();
        self.approvals_answered(&command, result.is_ok(), outdated);
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => return self.backend_failed(&error),
        };
        match command {
            BackendCommand::SetPermissionMode(mode) if outdated => {
                tracing::info!(event = "permission_mode_outdated");
                // The change may have reached the new session's process: set the
                // current mode again.
                if mode != self.approvals.mode {
                    self.command_in_background(BackendCommand::SetPermissionMode(
                        self.approvals.mode,
                    ));
                }
                return self.reply(&format!(
                    "The change to {mode} finished after the session changed, so it was \
                     dropped; the permission mode stays {}.",
                    self.approvals.mode
                ));
            }
            BackendCommand::SetPermissionMode(mode) => {
                self.approvals.mode = mode;
                if mode == PermissionMode::BypassPermissions {
                    return self.bypass_is_on();
                }
                self.bypass_is_over();
            }
            BackendCommand::Fork => {
                if let Some(id) = reply.session.clone() {
                    self.note_fork(&id, outdated);
                    if outdated {
                        tracing::info!(event = "fork_outdated");
                        return self.reply(&format!(
                            "The fork finished after the session changed, so it was not \
                             opened: session {id} in {}.",
                            folder.display()
                        ));
                    }
                    let key = super::folder_key(&self.folder);
                    let stored = id.clone();
                    self.save(|state| {
                        state.sessions.insert(key, stored);
                    });
                    self.session = Some(id);
                }
            }
            _ => {}
        }
        self.reply(text_or_done(&reply.text));
    }

    /// Stops what runs, or may run: a program can work without a word of it. Without any work an
    /// engine of the bridge would stop the next turn, so it is not asked then.
    async fn stop_work(&mut self) {
        let was_working = self.is_working();
        let is_seen = was_working || self.slot_commands > 0 || self.has_prompt_out();
        let stopped = if is_seen || self.backend.is_attached() {
            self.interrupt().await
        } else {
            Ok(Some(false))
        };
        // After a failure the work goes on.
        let Ok(stopped) = stopped else {
            return;
        };
        if self.turn.is_none() {
            // What comes after this is no part of the stopped work.
            self.work.forget();
        }
        self.say_stopped(stopped, is_seen, was_working);
    }

    fn say_stopped(&self, stopped: Option<bool>, is_seen: bool, was_working: bool) {
        if stopped == Some(false) {
            self.reply("Nothing is running.");
        } else if stopped == Some(true) && !was_working {
            // No turn is there whose end says it.
            self.reply("Stopped.");
        } else if stopped.is_none() && !is_seen && !self.backend.is_program_closed() {
            self.reply(&format!(
                "The stop was sent. {} does not say whether anything was running.",
                self.name
            ));
        }
    }

    /// A turn runs, or the program says that one began.
    pub(super) fn is_working(&self) -> bool {
        self.turn.is_some() || self.work.is_silent()
    }

    /// Whether there was something to stop. `None`: nobody knows. A failure is said here.
    async fn interrupt(&mut self) -> Result<Option<bool>, ()> {
        tracing::info!(event = "interrupt");
        self.contacts.checks.clear();
        match self.backend.stop_work().await {
            Ok(stopped) => {
                self.contacts.sends.stopped(self.clock.now_ms());
                Ok(stopped)
            }
            Err(error) => {
                self.backend_failed(&error);
                Err(())
            }
        }
    }

    /// A new session in the current folder, with the default permission mode.
    pub(super) async fn new_session(&mut self) {
        let mode = self.options.default_mode;
        match self
            .start_session(self.folder.clone(), None, mode, false, false)
            .await
        {
            Ok(started) => {
                self.approvals.mode = mode;
                let id = started.session_id.clone();
                self.adopt(self.folder.clone(), started).await;
                self.close_backend_requests("Declined: a new session started.");
                self.cancel_bypass_request();
                self.reply(&format!(
                    "New session {id} in {}. The goal, tasks and in-memory schedules of the \
                     old one have ended.{}",
                    self.folder.display(),
                    self.bypass_note()
                ));
            }
            Err(error) => self.start_failed(&error),
        }
    }

    /// `/cd`: a real folder inside the roots, with its own stored session (or a new one).
    async fn change_folder(&mut self, path: &str) {
        let folder = match folders::resolve(path, &self.folder, &self.options.roots) {
            Ok(folder) => folder,
            Err(error) => {
                let roots: Vec<String> = self
                    .options
                    .roots
                    .iter()
                    .map(|root| root.display().to_string())
                    .collect();
                return self.reply(&format!(
                    "Cannot switch to {path}: {error}. Allowed roots: {}",
                    roots.join(", ")
                ));
            }
        };
        let stored = self.stored_session(&folder);
        // Approvals turned off stay with the session they were turned off in.
        let mode = match self.approvals.mode {
            PermissionMode::BypassPermissions => self.options.default_mode,
            mode => mode,
        };
        match self
            .start_session(folder.clone(), stored.clone(), mode, true, false)
            .await
        {
            Ok(started) => {
                self.approvals.mode = mode;
                let resumed = stored.as_deref() == Some(started.session_id.as_str());
                let id = started.session_id.clone();
                self.adopt(folder, started).await;
                self.close_backend_requests("Declined: the folder changed.");
                self.cancel_bypass_request();
                let how = if resumed { "resumed" } else { "new" };
                self.reply(&format!(
                    "Folder {}; {how} session {id}.",
                    self.folder.display()
                ));
                self.warn_in_bypass();
            }
            Err(error) => self.start_failed(&error),
        }
    }

    async fn resume(&mut self, id: &str) {
        match self
            .start_session(
                self.folder.clone(),
                Some(id.to_owned()),
                self.approvals.mode,
                false,
                false,
            )
            .await
        {
            Ok(started) => {
                let is_same = self.session.as_ref() == Some(&started.session_id);
                self.adopt(self.folder.clone(), started).await;
                if !is_same {
                    self.approvals.contact_texts = ContactTexts::Maybe;
                }
                self.close_backend_requests("Declined: another session was resumed.");
                self.cancel_bypass_request();
                self.reply(&format!("Resumed session {id}."));
                self.warn_in_bypass();
            }
            Err(error) if error.kind == ErrorKind::SessionNotFound => {
                self.reply(&format!("No session {id} in this folder."));
            }
            Err(error) => self.start_failed(&error),
        }
    }

    /// A start for a command failed: say so, and start the current session again later.
    fn start_failed(&mut self, error: &BackendError) {
        self.backend_failed(error);
        self.running_since = None;
        self.announce_restart = true;
        self.schedule_restart();
    }

    async fn status(&mut self) {
        let status = match self.backend.status().await {
            Ok(status) => status,
            Err(error) => {
                tracing::warn!(event = "status_failed", code = error.code.as_str());
                Default::default()
            }
        };
        let unknown = || "unknown".to_owned();
        let own_agents = status.own_agent_tools;
        let mut lines = vec![
            format!(
                "Session: {}",
                self.session.clone().unwrap_or_else(|| "none".to_owned())
            ),
            format!("Folder: {}", self.folder.display()),
            format!("Model: {}", status.model.unwrap_or_else(unknown)),
            self.approvals_status(),
            format!("State: {}", if self.is_working() { "busy" } else { "idle" }),
            format!(
                "Running tasks: {}",
                status
                    .running_tasks
                    .map_or_else(unknown, |count| count.to_string())
            ),
            format!(
                "{}: {}",
                self.name,
                status
                    .version
                    .or_else(|| self.version.clone())
                    .unwrap_or_else(unknown)
            ),
        ];
        lines.extend(own_agents.map(|setting| format!("Own agents: {}", setting.describe())));
        self.reply(&lines.join("\n"));
    }
}

#[cfg(test)]
mod tests;
