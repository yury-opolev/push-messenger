//! Whether the owner's session asks before it uses a tool, and what its contacts may do
//! meanwhile. While approvals are off, or may be off, nothing a contact writes or says
//! reaches the backend: the text is counted as lost and never runs later. While a
//! contact's text is still at work, approvals are not switched off.

use std::collections::{HashMap, HashSet};

use push_sdk::UserId;
use tokio::time::Instant;

use crate::backend::{Answer, BackendCommand, PermissionMode, Started};
use crate::cards::{self, CardPlan};
use crate::core::Core;
use crate::core::calling::{Dialing, Purpose};
use crate::core::contacts::ContactChat;
use crate::core::own_agents::session_texts::Origin;
use crate::messenger::Messenger;

pub(in crate::core) mod bypass;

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

/// Whether the conversation holds texts from contacts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum ContactTexts {
    Nothing,
    /// It is from an earlier time.
    Maybe,
    Some,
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
    /// Whether the session's own window said that mode; `None` until it changes there.
    is_mode_known: Option<bool>,
    /// Changes to bypass the backend has not answered yet.
    switching: usize,
    /// A change to bypass failed or outlived its session: the backend may have made it.
    is_unsure: bool,
    goal: Goal,
    /// Goals the backend has not answered yet.
    setting_goals: usize,
    pub(in crate::core) contact_texts: ContactTexts,
    contact_work: ContactWork,
    /// The own agents told that their text was held back, and when.
    told_held_back: HashMap<UserId, Instant>,
    /// The session of which the owner heard, in this bypass, that it may hold others' texts.
    pub(in crate::core) warned_session: Option<String>,
}

impl Approvals {
    pub(in crate::core) fn new(mode: PermissionMode) -> Self {
        Self {
            mode,
            is_mode_known: None,
            switching: 0,
            is_unsure: false,
            goal: Goal::default(),
            setting_goals: 0,
            contact_texts: ContactTexts::Nothing,
            contact_work: ContactWork::default(),
            told_held_back: HashMap::new(),
            warned_session: None,
        }
    }

    /// The backend uses tools without asking the owner, or may.
    pub(in crate::core) fn may_be_off(&self) -> bool {
        self.mode == PermissionMode::BypassPermissions
            || self.switching > 0
            || self.is_unsure
            || self.may_have_goal()
    }

    /// The backend uses tools without asking the owner, as it said itself (`is_first_known`:
    /// it said the mode at the start).
    pub(in crate::core) fn are_known_off(&self, is_first_known: bool) -> bool {
        let is_bypass = self.mode == PermissionMode::BypassPermissions;
        (is_bypass && self.is_mode_known.unwrap_or(is_first_known))
            || matches!(self.goal, Goal::Set)
    }

    fn may_have_goal(&self) -> bool {
        self.setting_goals > 0 || matches!(self.goal, Goal::Set | Goal::Ending)
    }

    /// The commands that end what [`Approvals::may_be_off`] found.
    fn how_to_end(&self) -> &'static str {
        let is_goal_alone = self.mode != PermissionMode::BypassPermissions
            && self.switching == 0
            && !self.is_unsure;
        match (is_goal_alone, self.may_have_goal()) {
            (true, _) => "/goal without text",
            (false, true) => "/mode default and /goal without text",
            (false, false) => "/mode default",
        }
    }

    /// `command` goes to the backend.
    pub(super) fn sent(&mut self, command: &BackendCommand) {
        match command {
            BackendCommand::SetPermissionMode(PermissionMode::BypassPermissions) => {
                self.switching += 1;
            }
            BackendCommand::SetGoal(Some(_)) => {
                self.setting_goals += 1;
                self.goal = Goal::Set;
            }
            _ => {}
        }
    }

    /// A contact's text goes to the backend.
    fn contact_sent(&mut self) {
        self.contact_texts = ContactTexts::Some;
        self.contact_work.in_flight += 1;
    }

    /// The backend is done with a contact's text, or steered it into the running turn.
    pub(in crate::core) fn contact_prompted(&mut self, is_turn_running: bool) {
        self.contact_work.in_flight = self.contact_work.in_flight.saturating_sub(1);
        self.contact_work.is_in_turn |= is_turn_running;
    }

    /// The backend answered a goal that was sent.
    fn goal_answered(&mut self, is_ok: bool, is_outdated: bool) {
        self.setting_goals = self.setting_goals.saturating_sub(1);
        // After an error it may be set all the same, but not in a process that is gone.
        if is_ok || !is_outdated {
            self.goal = Goal::Set;
        }
    }

    /// The goal is cleared; a turn that runs still follows it.
    fn goal_cleared(&mut self, is_turn_running: bool) {
        self.goal = if is_turn_running {
            Goal::Ending
        } else {
            Goal::Off
        };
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
        if self.session.as_ref() != Some(&started.session_id) {
            let stored = self.state.get().sessions;
            let is_old = stored.values().any(|id| *id == started.session_id);
            self.approvals.contact_texts = if is_old {
                ContactTexts::Maybe
            } else {
                ContactTexts::Nothing
            };
        }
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
        match command {
            BackendCommand::SetPermissionMode(mode) => {
                self.mode_answered(*mode, is_ok, is_outdated);
            }
            BackendCommand::SetGoal(goal) => {
                let is_turn_running = self.turn.is_some();
                let approvals = &mut self.approvals;
                if goal.is_some() {
                    approvals.goal_answered(is_ok, is_outdated);
                } else if is_ok && !is_outdated {
                    approvals.goal_cleared(is_turn_running);
                }
            }
            _ => {}
        }
    }

    fn mode_answered(&mut self, mode: PermissionMode, is_ok: bool, is_outdated: bool) {
        let is_confirmed = is_ok && !is_outdated;
        if mode == PermissionMode::BypassPermissions {
            self.approvals.switching = self.approvals.switching.saturating_sub(1);
            self.approvals.is_unsure |= !is_confirmed;
        } else {
            self.approvals.is_unsure &= !is_confirmed;
        }
        if is_ok || !self.approvals.is_unsure {
            return;
        }
        if is_outdated {
            // It may have reached the new session: set the current mode again.
            let mode = self.approvals.mode;
            self.command_in_background(BackendCommand::SetPermissionMode(mode));
        } else {
            self.reply("Contacts are held back until you send /mode default.");
        }
    }

    pub(in crate::core) fn task_started(&mut self, id: String) {
        let contact_work = &mut self.approvals.contact_work;
        if contact_work.is_running() {
            contact_work.tasks.insert(id.clone());
        }
        self.work.task_started(id);
    }

    pub(in crate::core) fn task_ended(&mut self, id: &str) {
        self.approvals.contact_work.tasks.remove(id);
        self.work.task_ended(id);
    }

    /// A program replaced its engine: nobody says that the tasks of the old one ended.
    pub(in crate::core) fn engine_replaced(&mut self) {
        self.approvals.contact_work.tasks.clear();
        self.work.tasks_gone();
    }

    /// The session's own window changed the mode or the goal. The owner reads one line, and
    /// others' texts are held back from now on, or let in again. An unknown mode counts as one
    /// without approvals.
    pub(in crate::core) fn changed_there(&mut self, mode: Option<PermissionMode>, has_goal: bool) {
        self.approvals.is_mode_known = Some(mode.is_some());
        let mode = mode.unwrap_or(PermissionMode::BypassPermissions);
        let is_new_mode = self.approvals.mode != mode;
        self.approvals.mode = mode;
        let had_goal = self.approvals.may_have_goal();
        if has_goal {
            self.approvals.goal = Goal::Set;
        } else if had_goal {
            let is_turn_running = self.turn.is_some();
            self.approvals.goal_cleared(is_turn_running);
        }
        if is_new_mode {
            self.reply(&format!("Permission mode: {}.", mode.as_str()));
            self.note_outsiders();
        }
        match (had_goal, has_goal) {
            (false, true) => self.reply("A goal is set: no tool is asked for."),
            (true, false) => self.reply("The goal is cleared."),
            _ => {}
        }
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
                 and calls from your contacts do not reach {0} meanwhile, also when the goal \
                 is reached. Send /goal without text to end that.",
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
             that has ended. /stop ends the running turn, /tasks lists the tasks and \
             /task stop <id> ends one. If contacts write all the time, set \"Who can message \
             it\" to \"Only me\" in the app first.",
            self.name
        )
    }

    /// Whether a contact's text may go to the backend now; if not, it is counted, and the
    /// owner hears of it.
    pub(in crate::core) fn lets_contact_through(
        &mut self,
        user: UserId,
        chat: &ContactChat,
        origin: Option<Origin>,
    ) -> bool {
        let is_let_in =
            self.is_let_in_without_approvals(user) || self.leaves_it_to_the_program(origin);
        if self.approvals.may_be_off() && !is_let_in {
            tracing::info!(event = "contact_held_back");
            self.text_held_back(user, chat, origin);
            return false;
        }
        self.approvals.told_held_back.remove(&user);
        self.approvals.contact_sent();
        self.note_contact(user);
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

    /// The card that asks the owner to switch approvals off.
    pub(in crate::core) fn bypass_card(&self) -> CardPlan {
        let holds = match self.approvals.contact_texts {
            _ if !self.backend.accepts_contacts() => None,
            ContactTexts::Nothing => None,
            ContactTexts::Maybe => Some("may hold"),
            ContactTexts::Some => Some("holds"),
        };
        cards::bypass_card(&self.name, holds, self.options.own_agents_in_bypass)
    }

    /// The permission mode's lines in `/status`.
    pub(super) fn approvals_status(&self) -> String {
        let mode = match self.approvals.mode {
            PermissionMode::BypassPermissions if self.is_bypass_default() => {
                "bypassPermissions (approvals are OFF, also after /new: the default set on the \
                 agent's computer)"
            }
            PermissionMode::BypassPermissions => "bypassPermissions (approvals are OFF until /new)",
            mode => mode.as_str(),
        };
        if self.approvals.may_be_off() && self.backend.accepts_contacts() {
            return format!(
                "Permission mode: {mode}\nContacts: held back{} ({} works, or may work, without \
                 your approval). To end this, send {}.{}",
                self.exception_for_own_agents(),
                self.name,
                self.approvals.how_to_end(),
                self.why_own_agents_are_out()
            );
        }
        format!("Permission mode: {mode}")
    }
}

#[cfg(test)]
mod tests;
