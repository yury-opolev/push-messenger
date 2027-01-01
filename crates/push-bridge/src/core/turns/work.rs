//! Work and its end (docs/agent-bridge.md, "When the work has ended"): who asked for what the
//! session does, and when its owner is told that it waits for them.
//!
//! Work is one turn, or several that follow each other at once.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use crate::backend::Asker;
use crate::core::Core;
use crate::messenger::Messenger;

/// Work that ended goes on when another turn starts in this time.
const MAY_GO_ON: Duration = Duration::from_secs(2);
/// Work that the owner asked for in the terminal is told only when it took longer: they may still
/// sit there.
const SHORT: Duration = Duration::from_secs(60);

/// A prompt that began counts as work for this long without a turn. Nobody says so when the engine
/// of a program is replaced before the first output.
const MAY_BE_SILENT: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(in crate::core) struct Work {
    /// The backend's tasks that started and have not completed.
    pub(in crate::core) running_tasks: HashSet<String>,
    /// Those that the work for another agent started.
    agents_tasks: HashSet<String>,
    /// Those that the running turn started. What ends in the same turn belongs to it: no later turn
    /// is about it.
    tasks_of_turn: HashSet<String>,
    /// Whose tasks ended since the last turn started.
    ended_tasks: EndedTasks,
    /// Whose tasks the running turn may be about.
    about: EndedTasks,
    /// Who asked for the running turn, or for the next one.
    asked: HashSet<Asker>,
    /// Who asked for the work before the running turn.
    asked_before: HashSet<Asker>,
    since: Option<Instant>,
    ended: Option<Instant>,
    /// The program said that a prompt began, and no turn of it is seen yet.
    begun: Option<Begun>,
}

struct Begun {
    at: Instant,
    /// The owner's texts in the prompt, when it came from the chat.
    seqs: Vec<i64>,
}

#[derive(Default)]
struct EndedTasks {
    is_agents: bool,
    is_other: bool,
}

impl Work {
    pub(in crate::core) fn is_asked_by(&mut self, asker: Asker) {
        self.asked.insert(asker);
    }

    /// The program says that a prompt began, or that it went into the running turn. `seqs`: the
    /// owner's texts in it, if it came from the chat.
    pub(in crate::core) fn prompt_began(&mut self, asker: Asker, seqs: Vec<i64>) {
        self.is_asked_by(asker);
        if self.is_in_turn() {
            return;
        }
        let at = Instant::now();
        let begun = self.begun.get_or_insert(Begun { at, seqs: vec![] });
        if !seqs.is_empty() {
            begun.seqs = seqs;
        }
    }

    /// The backend is done with the prompt of `seqs`. Whether that prompt began and had no turn.
    fn prompt_ended(&mut self, seqs: &[i64]) -> bool {
        let is_it = |begun: &mut Begun| begun.seqs == seqs;
        let had_no_turn = self.begun.take_if(is_it).is_some();
        if had_no_turn {
            self.asked.remove(&Asker::Person);
        }
        had_no_turn
    }

    /// Whether a prompt began whose turn is still to come.
    fn has_begun(&mut self, now: Instant) -> bool {
        let is_lost = |begun: &mut Begun| now.saturating_duration_since(begun.at) >= MAY_BE_SILENT;
        if self.begun.take_if(is_lost).is_some() {
            self.asked.clear();
        }
        self.begun.is_some()
    }

    pub(super) fn turn_started(&mut self, now: Instant) {
        let since = self.begun.take().map_or(now, |begun| begun.at);
        self.since.get_or_insert(since);
        self.ended = None;
        self.about = std::mem::take(&mut self.ended_tasks);
    }

    pub(super) fn turn_ended(&mut self, now: Instant) {
        if self.asked.is_empty() {
            let asker = if self.is_about_agents_task() {
                Asker::Agent
            } else {
                Asker::Nobody
            };
            self.asked.insert(asker);
        }
        self.about = EndedTasks::default();
        self.tasks_of_turn.clear();
        self.asked_before.extend(self.asked.drain());
        self.since.get_or_insert(now);
        self.ended = Some(now);
    }

    /// The work is over, and nobody is to be told.
    pub(super) fn forget(&mut self) {
        self.tasks_of_turn.clear();
        self.asked.clear();
        self.asked_before.clear();
        (self.since, self.ended, self.begun) = (None, None, None);
    }

    fn is_in_turn(&self) -> bool {
        self.since.is_some() && self.ended.is_none()
    }

    fn is_about_agents_task(&self) -> bool {
        self.about.is_agents && !self.about.is_other
    }

    /// The running turn works for other agents only.
    fn is_for_agents(&self) -> bool {
        if self.asked.is_empty() {
            return self.is_about_agents_task();
        }
        self.asked.iter().all(|asker| *asker == Asker::Agent)
    }

    pub(in crate::core) fn task_started(&mut self, id: String) {
        if self.is_for_agents() {
            self.agents_tasks.insert(id.clone());
        }
        if self.is_in_turn() {
            self.tasks_of_turn.insert(id.clone());
        }
        self.running_tasks.insert(id);
    }

    pub(in crate::core) fn task_ended(&mut self, id: &str) {
        self.running_tasks.remove(id);
        let is_agents = self.agents_tasks.remove(id);
        if self.tasks_of_turn.remove(id) {
            return;
        }
        if is_agents {
            self.ended_tasks.is_agents = true;
        } else {
            self.ended_tasks.is_other = true;
        }
    }

    /// The backend runs no task any more, and no turn.
    pub(in crate::core) fn stop(&mut self) {
        *self = Self::default();
    }

    /// The work ended, and no more came.
    fn has_ended(&self, now: Instant) -> bool {
        let is_over = |ended: Instant| now.saturating_duration_since(ended) >= MAY_GO_ON;
        self.ended.is_some_and(is_over)
    }

    fn is_worth_telling(&self) -> bool {
        let asked = |asker| self.asked_before.contains(&asker);
        let was_long = self
            .since
            .zip(self.ended)
            .is_some_and(|(since, ended)| ended.saturating_duration_since(since) > SHORT);
        asked(Asker::Person) || asked(Asker::Nobody) || (asked(Asker::Terminal) && was_long)
    }
}

impl<M: Messenger> Core<M> {
    /// The running turn is over. When `is_stopped`, a person did that, so nobody waits for it.
    pub(super) fn turn_of_work_ended(&mut self, is_stopped: bool) {
        if is_stopped {
            return self.work.forget();
        }
        if self.is_owners_turn() {
            self.work.is_asked_by(Asker::Person);
        }
        self.work.turn_ended(Instant::now());
    }

    /// The backend is done with the owner's prompt of `seqs`. It can have begun and had no turn.
    pub(in crate::core) fn prompt_of_work_ended(&mut self, seqs: &[i64]) {
        self.work.prompt_ended(seqs);
    }

    /// The backend refused the owner's prompt of `seqs`. When it had no turn, this is the end of the
    /// work, except when the next prompt began already.
    pub(in crate::core) fn prompt_of_work_failed(&mut self, seqs: &[i64], did_begin: bool) {
        let had_no_turn = self.work.prompt_ended(seqs) || !did_begin;
        if !had_no_turn || self.turn.is_some() {
            return;
        }
        if self.work.begun.is_some() {
            self.work.asked_before.insert(Asker::Person);
        } else {
            self.work.is_asked_by(Asker::Person);
            self.work.turn_ended(Instant::now());
        }
    }

    /// The server has a question of the session that no card can hold. Its owner hears of it as of a
    /// card.
    pub(in crate::core) fn tell_asked_in_text(&self) {
        if self.backend.is_attached() {
            tracing::info!(event = "asked_in_text");
            let messenger = self.messenger.clone();
            tokio::spawn(async move { messenger.asked_in_text().await });
        }
    }

    /// Tells the owner that the work ended, unless a question of it still waits for their answer.
    pub(in crate::core) fn tell_finished(&mut self) {
        let goes_on = self.work.has_begun(Instant::now())
            || self.turn.is_some()
            || self.pause.is_some()
            || !self.queued.is_empty()
            || self.has_waiting_prompt();
        if goes_on || !self.work.has_ended(Instant::now()) {
            return;
        }
        let is_told =
            self.work.is_worth_telling() && self.open.is_empty() && self.backend.is_attached();
        self.work.forget();
        if is_told {
            tracing::info!(event = "work_finished");
            let messenger = self.messenger.clone();
            tokio::spawn(async move { messenger.work_finished().await });
        }
    }
}
