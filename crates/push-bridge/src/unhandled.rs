//! What the bridge remembers across restarts about texts that did not reach the backend.
//! It holds ids, counts and positions, never a text.

use std::collections::BTreeMap;

use crate::backend::Delivery;
use crate::messenger::Range;
use serde::{Deserialize, Serialize};

/// The part of `state.json` about texts that were not handled. The keys are ids as text.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unhandled {
    /// The chats with texts that wait, each with the `seq` of the first and of the last
    /// one: a next run takes them up.
    pub waiting: BTreeMap<String, Range>,
    /// How many texts of each sender were lost since the owner was told.
    pub lost: BTreeMap<String, usize>,
    /// When the owner was told last (Unix ms).
    pub told_at_ms: Option<i64>,
    /// The chats with a text that nobody will handle, each with the `seq` of the first:
    /// no read position passes it.
    pub held: BTreeMap<String, i64>,
    /// The chats with a text the backend was given and has not taken, each with its `seq`.
    pub handed: BTreeMap<String, i64>,
    /// The texts of other sessions that the program got and did not decide on, by chat and
    /// `seq`: the next run gives them again.
    pub undecided: BTreeMap<String, BTreeMap<i64, Undecided>>,
    /// The owner's texts that wait: the next run says so if this one stops first.
    pub owner: Option<OwnerTexts>,
}

/// A text of another session that waits for a decision, or whose sender waits for the word on it.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Undecided {
    /// Its sender heard that it waits.
    pub is_told: bool,
    /// The last word on it, while the server may not have the card with it.
    pub decided: Option<Delivery>,
}

/// The owner's texts that wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerTexts {
    pub first: i64,
    pub last: i64,
    pub count: usize,
}
