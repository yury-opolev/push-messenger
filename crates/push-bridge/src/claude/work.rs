//! Whose message Claude works on, as far as the session's hooks say. When that is not
//! certain, the stricter rule counts.

use super::gate::Guest;
use crate::coda::frame::FENCE_NOTE;
use crate::config::OwnAgentTools;

/// How many messages of contacts may wait to be begun or ended.
const MAX_PUSHED: usize = 32;

/// A contact's message that Claude got and has not ended.
#[derive(Debug)]
struct Pushed {
    guest: Guest,
    /// What only this message holds.
    mark: String,
    has_begun: bool,
}

/// What the last hook said.
#[derive(Debug, Default)]
enum Now {
    /// No hook named a prompt since this process started: a turn may be running.
    #[default]
    Unknown,
    /// Claude works, and no contact's message is part of it.
    Owner,
    Contact {
        guest: Guest,
        /// The message; `None` when this process did not push it, or it is not alone.
        mark: Option<String>,
    },
    /// Claude stopped. What still runs may belong to the contact it worked for.
    Rest(Option<Guest>),
}

#[derive(Debug, Default)]
pub(super) struct Work {
    pushed: Vec<Pushed>,
    /// The message whose turn the bridge waits for.
    open: Option<String>,
    now: Now,
}

/// The hook brought no prompt: it is empty, or still the hook's placeholder.
fn is_unnamed(prompt: &str) -> bool {
    prompt.trim().is_empty() || prompt.starts_with("${")
}

/// Of two guests, the one that may do less.
fn stricter(one: Guest, other: Guest) -> Guest {
    if one.is_own_agent { other } else { one }
}

impl Work {
    /// No further message may be pushed until one has ended.
    pub fn is_full(&self) -> bool {
        self.pushed.len() >= MAX_PUSHED
    }

    pub fn push(&mut self, mark: &str, guest: Guest) {
        self.open = Some(mark.to_owned());
        self.pushed.push(Pushed {
            guest,
            mark: mark.to_owned(),
            has_begun: false,
        });
    }

    /// The message with `mark` was pushed, the bridge waits for it, and no hook has spoken of
    /// it yet.
    pub fn is_waiting_for(&self, mark: &str) -> bool {
        self.waiting().is_some_and(|pushed| pushed.mark == mark)
    }

    fn waiting(&self) -> Option<&Pushed> {
        let open = self.open.as_deref()?;
        let mut pushed = self.pushed.iter();
        pushed.find(|pushed| pushed.mark == open && !pushed.has_begun)
    }

    /// Claude begins with `prompt`.
    pub fn begin(&mut self, prompt: &str) {
        let (found, now) = self.read(prompt);
        for index in found {
            self.pushed[index].has_begun = true;
        }
        self.now = match (std::mem::take(&mut self.now), now) {
            // Its end was not reported, so it may still go on.
            (Now::Contact { guest, .. }, Now::Owner) => Now::Contact { guest, mark: None },
            (Now::Contact { guest, mark }, Now::Contact { mark: next, .. })
                if mark.is_some() && mark == next =>
            {
                Now::Contact { guest, mark }
            }
            (Now::Contact { guest, .. }, Now::Contact { guest: next, .. }) => Now::Contact {
                guest: stricter(guest, next),
                mark: None,
            },
            (_, now) => now,
        };
    }

    /// The pushed messages in `prompt`, and what it makes Claude work on.
    fn read(&self, prompt: &str) -> (Vec<usize>, Now) {
        let pushed = self.pushed.iter().enumerate();
        let found: Vec<usize> = pushed
            .filter(|(_, pushed)| prompt.contains(&pushed.mark))
            .map(|(index, _)| index)
            .collect();
        let frames = prompt.matches(FENCE_NOTE).count();
        let guests = found.iter().map(|&index| self.pushed[index].guest.clone());
        let now = match guests.reduce(stricter) {
            Some(guest) => {
                let is_alone = found.len() == 1 && frames == 1;
                let mark = is_alone.then(|| self.pushed[found[0]].mark.clone());
                Now::Contact { guest, mark }
            }
            // A contact's message from before this process, or a hook that says nothing.
            None if frames > 0 || is_unnamed(prompt) => Now::Contact {
                guest: Guest::unknown(),
                mark: None,
            },
            None => Now::Owner,
        };
        (found, now)
    }

    /// Claude is done with what it worked on. The mark of the message that the bridge waits
    /// for and that has not begun.
    pub fn stop(&mut self) -> Option<String> {
        self.now = match std::mem::take(&mut self.now) {
            Now::Contact { guest, .. } => Now::Rest(Some(guest)),
            Now::Rest(guest) => Now::Rest(guest),
            // A stop says nothing about what this process has not seen.
            Now::Unknown => Now::Rest(Some(Guest::unknown())),
            Now::Owner => Now::Rest(None),
        };
        self.pushed.retain(|pushed| !pushed.has_begun);
        self.waiting().map(|pushed| pushed.mark.clone())
    }

    /// The bridge waits for no message any more. One that has not begun is still known.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// Whom Claude works for when that is not the owner, and who decides about the tools.
    pub fn rule(&self, own_agents: OwnAgentTools) -> (Option<&Guest>, OwnAgentTools) {
        if let Some(waiting) = self.waiting() {
            let guest = match &self.now {
                Now::Contact { guest, .. } if !guest.is_own_agent => guest,
                _ => &waiting.guest,
            };
            return (Some(guest), OwnAgentTools::Ask);
        }
        match &self.now {
            Now::Unknown => (Some(Guest::UNKNOWN), OwnAgentTools::Ask),
            Now::Owner => (None, own_agents),
            Now::Contact { guest, mark } => {
                // Somebody else's message may still join this turn.
                let is_certain = mark.is_some() && !self.has_stranger_waiting();
                let rule = if is_certain {
                    own_agents
                } else {
                    OwnAgentTools::Ask
                };
                (Some(guest), rule)
            }
            // A message that has not begun may begin without a hook.
            Now::Rest(guest) => {
                let next = self.pushed.first().map(|pushed| &pushed.guest);
                (guest.as_ref().or(next), OwnAgentTools::Ask)
            }
        }
    }

    fn has_stranger_waiting(&self) -> bool {
        let mut pushed = self.pushed.iter();
        pushed.any(|pushed| !pushed.has_begun && !pushed.guest.is_confirmed)
    }

    /// The contact whose message Claude works on, if the bridge knows them.
    pub fn guest(&self) -> Option<&Guest> {
        let (guest, _) = self.rule(OwnAgentTools::Ask);
        guest.filter(|guest| **guest != Guest::unknown())
    }
}

#[cfg(test)]
mod tests;
