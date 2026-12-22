//! Whether the owner's session asks before it uses a tool, and what its contacts may do
//! meanwhile. While approvals are off, or may be off, nothing a contact writes or says
//! reaches the backend: the text is counted as lost and never runs later. While a
//! contact's text is still at work, approvals are not switched off.

use std::collections::HashSet;

use push_sdk::UserId;

use crate::backend::{Answer, BackendCommand, PermissionMode, Started};
use crate::core::Core;
use crate::core::calling::{Dialing, Purpose};
use crate::messenger::Messenger;

/// Why a contact cannot be called now.
pub(in crate::core) const CONTACTS_HELD_BACK: &str =
    "contacts are held back while the agent works without the owner's approval";

/// A goal: the backend then decides about its tools itself and asks nobody.
#[derive(Default)]
enum Goal {
    /// The process is new or gone: its start says.
    #[default]
    Unknown,
    Off,
    /// Set, or sent and maybe set.
    Set,
    /// Cleared, but the running turn may still follow it.
    Ending,
}

/// What a contact's texts may still be doing in the backend.
#[derive(Default)]
struct ContactWork {
    /// Texts the backend is not done with.
    in_flight: usize,
    /// The running turn may hold one.
    is_in_turn: bool,
    /// Tasks started while one was at work.
    tasks: HashSet<String>,
}

impl ContactWork {
    fn is_running(&self) -> bool {
        self.in_flight > 0 || self.is_in_turn || !self.tasks.is_empty()
    }
}

pub(in crate::core) struct Approvals {
    /// The mode the backend confirmed last.
    pub(in crate::core) mode: PermissionMode,
    /// Changes to bypass the backend has not answered yet.
    switching: usize,
    /// A change to bypass failed or outlived its session: the backend may have made it.
    is_unsure: bool,
    goal: Goal,
    contact_work: ContactWork,
}

impl Approvals {
    pub(in crate::core) fn new(mode: PermissionMode) -> Self {
        Self {
            mode,
            switching: 0,
            is_unsure: false,
            goal: Goal::default(),
            contact_work: ContactWork::default(),
        }
    }

    /// The backend uses tools without asking the owner, or may.
    pub(in crate::core) fn may_be_off(&self) -> bool {
        self.mode == PermissionMode::BypassPermissions
            || self.switching > 0
            || self.is_unsure
            || matches!(self.goal, Goal::Set | Goal::Ending)
    }

    /// `command` goes to the backend.
    pub(super) fn sent(&mut self, command: &BackendCommand) {
        match command {
            BackendCommand::SetPermissionMode(PermissionMode::BypassPermissions) => {
                self.switching += 1;
            }
            BackendCommand::SetGoal(Some(_)) => self.goal = Goal::Set,
            _ => {}
        }
    }

    /// A contact's text goes to the backend.
    fn contact_sent(&mut self) {
        self.contact_work.in_flight += 1;
    }

    /// The backend is done with a contact's text, or steered it into the running turn.
    pub(in crate::core) fn contact_prompted(&mut self, is_turn_running: bool) {
        self.contact_work.in_flight = self.contact_work.in_flight.saturating_sub(1);
        self.contact_work.is_in_turn |= is_turn_running;
    }

    /// The backend answered a change of the goal; a turn that runs still follows the old one.
    fn goal_answered(&mut self, is_set: bool, is_cleared: bool, is_turn_running: bool) {
        if is_set {
            self.goal = Goal::Set;
        } else if is_cleared {
            self.goal = if is_turn_running {
                Goal::Ending
            } else {
                Goal::Off
            };
        }
    }

    pub(in crate::core) fn turn_ended(&mut self) {
        self.contact_work.is_in_turn = false;
        if matches!(self.goal, Goal::Ending) {
            self.goal = Goal::Off;
        }
    }

    /// The backend's process ended, and its turn, tasks and goal with it.
    pub(in crate::core) fn process_gone(&mut self) {
        self.goal = Goal::Unknown;
        self.contact_work.is_in_turn = false;
        self.contact_work.tasks.clear();
    }
}

impl<M: Messenger> Core<M> {
    /// A session started, in the mode the core asked for; called before the core takes it.
    pub(in crate::core) fn approvals_after_start(&mut self, started: &Started) {
        let engine = &started.engine_instance;
        if engine.is_some() && *engine != self.engine_instance {
            self.approvals.process_gone();
        }
        self.approvals.is_unsure = false;
        if !matches!(self.approvals.goal, Goal::Unknown) {
            return;
        }
        let is_restored = started
            .restored
            .as_ref()
            .is_some_and(|restored| restored.settings.iter().any(|name| name == "goal"));
        self.approvals.goal = if is_restored || self.backend.starts_with_goal() {
            Goal::Set
        } else {
            Goal::Off
        };
    }

    /// The backend answered `command`; `is_outdated`: the session changed meanwhile.
    pub(super) fn approvals_answered(
        &mut self,
        command: &BackendCommand,
        is_ok: bool,
        is_outdated: bool,
    ) {
        let is_confirmed = is_ok && !is_outdated;
        match command {
            BackendCommand::SetPermissionMode(PermissionMode::BypassPermissions) => {
                self.approvals.switching = self.approvals.switching.saturating_sub(1);
                self.approvals.is_unsure |= !is_confirmed;
                if !is_ok && is_outdated {
                    // It may have reached the new session: set the current mode again.
                    let mode = self.approvals.mode;
                    self.command_in_background(BackendCommand::SetPermissionMode(mode));
                }
            }
            BackendCommand::SetPermissionMode(_) => self.approvals.is_unsure &= !is_confirmed,
            BackendCommand::SetGoal(goal) => {
                let is_cleared = goal.is_none() && is_confirmed;
                self.approvals.goal_answered(
                    goal.is_some() && is_ok,
                    is_cleared,
                    self.turn.is_some(),
                );
            }
            _ => {}
        }
    }

    pub(in crate::core) fn task_started(&mut self, id: String) {
        let contact_work = &mut self.approvals.contact_work;
        if contact_work.is_running() {
            contact_work.tasks.insert(id.clone());
        }
        self.running_tasks.insert(id);
    }

    pub(in crate::core) fn task_ended(&mut self, id: &str) {
        self.approvals.contact_work.tasks.remove(id);
        self.running_tasks.remove(id);
    }

    /// The owner approved bypass.
    pub(in crate::core) fn turn_approvals_off(&mut self) {
        if self.is_contact_at_work() {
            return self.reply(&format!("Approvals stay on: {}", self.contact_at_work()));
        }
        let bypass = PermissionMode::BypassPermissions;
        self.command_in_background(BackendCommand::SetPermissionMode(bypass));
    }

    /// `/goal`; an empty `goal` clears it.
    pub(super) fn set_goal(&mut self, goal: String) {
        if goal.trim().is_empty() {
            return self.command_in_background(BackendCommand::SetGoal(None));
        }
        if self.is_contact_at_work() {
            return self.reply(&format!("The goal is not set: {}", self.contact_at_work()));
        }
        if self.backend.accepts_contacts() {
            self.reply(&format!(
                "While a goal is set, {0} decides about its tools without asking you. Texts \
                 and calls from your contacts do not reach {0} meanwhile.",
                self.name
            ));
        }
        self.command_in_background(BackendCommand::SetGoal(Some(goal)));
    }

    /// A contact's text may still use tools, or a call with a contact runs or begins.
    fn is_contact_at_work(&self) -> bool {
        let purposes = [
            self.call.as_ref().and_then(|call| call.purpose.as_ref()),
            self.dialing.as_ref().map(Dialing::purpose),
        ];
        let is_on_call = purposes
            .into_iter()
            .flatten()
            .any(|purpose| matches!(purpose, Purpose::Contact { .. }));
        is_on_call || self.approvals.contact_work.is_running()
    }

    fn contact_at_work(&self) -> String {
        format!(
            "{} still works on something from a contact, or talks with one. Try again when \
             that has ended. /stop ends the running turn, /tasks lists the tasks.",
            self.name
        )
    }

    /// Whether a contact's text may go to the backend now; if not, it is counted, and the
    /// owner hears of it.
    pub(in crate::core) fn lets_contact_through(&mut self, user: UserId) -> bool {
        if self.approvals.may_be_off() {
            tracing::info!(event = "contact_held_back");
            self.contacts.waiting.lose(user, 1);
            return false;
        }
        self.approvals.contact_sent();
        true
    }

    /// The answer of `user` to the backend's question: none while approvals are off.
    pub(in crate::core) fn contact_answer(&mut self, user: UserId, answer: Answer) -> Answer {
        if !self.approvals.may_be_off() {
            return answer;
        }
        tracing::info!(event = "contact_answer_held_back");
        self.contacts.waiting.lose(user, 1);
        Answer::Decline
    }

    /// The permission mode's lines in `/status`.
    pub(super) fn approvals_status(&self) -> String {
        let mode = match self.approvals.mode {
            PermissionMode::BypassPermissions => "bypassPermissions (approvals are OFF until /new)",
            mode => mode.as_str(),
        };
        if self.approvals.may_be_off() && self.backend.accepts_contacts() {
            return format!(
                "Permission mode: {mode}\nContacts: held back ({} works, or may work, without \
                 your approval)",
                self.name
            );
        }
        format!("Permission mode: {mode}")
    }
}

#[cfg(test)]
mod tests;
