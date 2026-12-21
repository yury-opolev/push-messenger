//! The call history rows of the in-memory store.

use std::collections::btree_map::Entry;

use super::{State, missing};
use crate::calls::{CallHistoryRow, CallKeys};
use crate::error::DomainResult;

/// Stores the rows that are not stored yet, as Postgres does with `ON CONFLICT DO
/// NOTHING`. Returns the `(user, call)` of each row stored now.
pub(super) fn insert(state: &mut State, rows: &[CallHistoryRow]) -> DomainResult<CallKeys> {
    for row in rows {
        if !state.users.contains(&row.user) || !state.users.contains(&row.peer) {
            return Err(missing("user"));
        }
    }
    let mut stored = Vec::new();
    for row in rows {
        let key = (row.user, row.call_id);
        if let Entry::Vacant(slot) = state.call_history.entry(key) {
            slot.insert((row.clone(), None));
            stored.push(key);
        }
    }
    Ok(stored)
}
