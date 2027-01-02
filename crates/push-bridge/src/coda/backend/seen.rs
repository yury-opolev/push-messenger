//! When a turn is seen. `event/activity` says it at once. Without it, as from Coda's terminal before
//! it passed that on, a turn starts with its first output.

use serde_json::Value;

use super::{Tracker, flag, optional_text, text};
use crate::backend::BackendEvent;

/// The engine behind the events.
#[derive(Default)]
pub(super) struct Engine {
    /// The last one that was named.
    last: Option<String>,
    /// The present event names it.
    is_named_now: bool,
    /// The open turn is known to be of this one. What a program tells from its own memory names none.
    has_turn: bool,
}

impl Engine {
    pub(super) fn begins_turn(&mut self) {
        self.has_turn = self.is_named_now;
    }
}

impl Tracker {
    /// Without state events a turn starts with its first content.
    pub(super) fn open_legacy_turn(&mut self, events: &mut Vec<BackendEvent>) {
        if !self.state_events && !self.turn_open {
            self.open_turn(events);
        }
    }

    pub(super) fn activity(&mut self, params: &Value, events: &mut Vec<BackendEvent>) {
        let was_legacy = !std::mem::replace(&mut self.state_events, true);
        let turn = text(params, "turnId");
        if self.turn.as_deref() == Some(turn.as_str()) {
            return;
        }
        if was_legacy && self.turn_open {
            // Its first output opened it already.
            self.turn = Some(turn);
            return;
        }
        // Compaction, fork and rewind hold the turn slot but are no reply. A turn can compact too:
        // its next phase says so.
        if matches!(text(params, "phase").as_str(), "compacting" | "maintenance") {
            self.turn = None;
            self.turn_open = false;
        } else {
            self.turn = Some(turn);
            self.open_turn(events);
        }
    }

    pub(super) fn turn_ended(&mut self, params: &Value, events: &mut Vec<BackendEvent>) {
        self.state_events = true;
        let turn = optional_text(params, "turnId");
        // Without an activity, the turn that its first output opened is the only one.
        let same = turn.is_none() || self.turn.is_none() || turn == self.turn;
        if self.turn_open && same {
            self.end_turn(flag(params, "interrupted"), events);
        }
    }

    /// Most events name their engine. When another one speaks, the turn and the tasks of the old one
    /// are over. A turn that began without a name belongs to the engine that is named next.
    pub(super) fn spoken_by(&mut self, params: &Value, events: &mut Vec<BackendEvent>) {
        let Some(name) = optional_text(params, "engineInstanceId") else {
            self.engine.is_named_now = false;
            return;
        };
        self.engine.is_named_now = true;
        let turn = optional_text(params, "turnId");
        let is_of_turn = turn.is_some() && turn == self.turn;
        let previous = self.engine.last.replace(name);
        let is_new = previous.is_some() && previous != self.engine.last;
        if is_new {
            if self.turn_open && self.engine.has_turn && !is_of_turn {
                self.end_turn(false, events);
            }
            self.tasks.clear();
            events.push(BackendEvent::EngineReplaced);
        }
        // A late event of the old engine, without the number of the turn, says nothing about it.
        self.engine.has_turn |= is_new || is_of_turn;
    }

    /// One whose first request fails had no content, and it ends all the same.
    pub(super) fn end_legacy_turn(&mut self, interrupted: bool, events: &mut Vec<BackendEvent>) {
        if !self.state_events {
            self.open_legacy_turn(events);
            self.end_turn(interrupted, events);
        }
    }
}
