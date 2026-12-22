//! What the bridge remembers across restarts about contacts' texts that did not reach the
//! backend. It holds ids and counts, never a text.

use std::collections::BTreeMap;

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
}
