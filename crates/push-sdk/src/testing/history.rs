//! The fake gateway's history pages.

use push_proto::v1::{Deliver, FetchHistory, HistoryPage};

use super::{Log, conversation_of};

pub(super) fn page(log: &Log, fetch: &FetchHistory) -> HistoryPage {
    let conversation = conversation_of(&fetch.conversation_id);
    let before = fetch.before_seq.unwrap_or(i64::MAX);
    let older: Vec<&Deliver> = log
        .entries
        .get(&conversation)
        .map(|entries| entries.iter().filter(|entry| entry.seq < before).collect())
        .unwrap_or_default();
    let limit = match fetch.limit {
        0 => 100,
        limit => limit.min(100) as usize,
    };
    let skip = older.len().saturating_sub(limit);
    HistoryPage {
        entries: older[skip..].iter().map(|entry| (*entry).clone()).collect(),
        has_more: skip > 0,
        reaction_rev: None,
    }
}
