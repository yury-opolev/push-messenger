//! What the bridge remembers across restarts about contacts' texts that did not reach the
//! backend. It holds ids and counts, never a text.

use std::collections::BTreeMap;

use push_sdk::UserId;
use serde::{Deserialize, Serialize};

/// The part of `state.json` about texts that were not handled. The keys are ids as text.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unhandled {
    /// The chats with texts that wait, each with the `seq` of the first one: a next run
    /// takes them up.
    pub waiting: BTreeMap<String, i64>,
    /// How many texts of each sender were lost since the owner was told; the empty key
    /// counts those of senders not named.
    pub lost: BTreeMap<String, usize>,
    /// When the owner was told last (Unix ms).
    pub told_at_ms: Option<i64>,
}

impl Unhandled {
    /// `count` more texts of `sender` were lost.
    pub fn lose(&mut self, sender: Option<UserId>, count: usize) {
        if count > 0 {
            let sender = sender.map(|user| user.to_string()).unwrap_or_default();
            *self.lost.entry(sender).or_default() += count;
        }
    }
}
