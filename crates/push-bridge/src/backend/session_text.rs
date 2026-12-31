//! Texts between the sessions of one owner: what became of one, and what the program in whose
//! window a session runs hears about them.

use super::ContactInfo;

/// What became of a text in the session that got it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// The owner decides about it in the receiving session.
    Waiting,
    /// That session works on it.
    Taken,
    /// The owner refused it there.
    Refused,
    /// That session takes no requests of other sessions.
    Closed,
    /// It was not delivered: that session works without approvals, and nothing there decides
    /// about texts of other sessions.
    ApprovalsOff,
}

/// Each state with its name, for a program and in a card, and the words for a person.
const STATES: [(Delivery, &str, &str); 5] = [
    (
        Delivery::Waiting,
        "waiting",
        "Your message waits for the owner.",
    ),
    (Delivery::Taken, "taken", "This session took your message."),
    (
        Delivery::Refused,
        "refused",
        "The owner refused your message.",
    ),
    (
        Delivery::Closed,
        "closed",
        "This session takes no requests of other sessions.",
    ),
    (
        Delivery::ApprovalsOff,
        "approvals_off",
        "Not delivered: this session works without approvals now.",
    ),
];

impl Delivery {
    pub fn as_str(self) -> &'static str {
        STATES[self as usize].1
    }

    /// For a person.
    pub fn words(self) -> &'static str {
        STATES[self as usize].2
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(STATES.iter().find(|(_, known, _)| *known == name)?.0)
    }
}

/// News for the program in whose window the session runs. None of it is a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowNews {
    /// What became of the last message to the session `to`.
    Delivery { to: ContactInfo, state: Delivery },
    /// A text of this session was not passed on, because approvals are off.
    Refused(ContactInfo),
}
