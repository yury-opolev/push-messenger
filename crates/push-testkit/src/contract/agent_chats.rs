//! The messages that the limit between agents counts.

use std::num::NonZeroU32;

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{ClientMsgId, ContentType, ConversationId, Entry, EntryKind, Store, Tx};

use super::{conversation, entry, start, store_with};
use crate::{Backend, Case, case_list};

/// An entry stored `seq` seconds after the start.
fn stored(conversation: ConversationId, seq: i64, kind: EntryKind) -> Entry {
    let system = kind == EntryKind::System;
    Entry {
        kind,
        target_seq: matches!(kind, EntryKind::Edit | EntryKind::Delete).then_some(1),
        content_type: if system {
            ContentType::SystemEvent
        } else {
            ContentType::Text
        },
        server_ts: at(seq),
        ..entry(conversation, seq, ClientMsgId::new())
    }
}

fn at(seconds: i64) -> DateTime<Utc> {
    start() + TimeDelta::seconds(seconds)
}

async fn newest<T: Tx>(tx: &mut T, conversation: ConversationId) -> Vec<Option<DateTime<Utc>>> {
    let mut times = Vec::new();
    for nth in 1..=4 {
        let nth = NonZeroU32::new(nth).unwrap();
        times.push(tx.nth_newest_message_at(conversation, nth).await.unwrap());
    }
    times
}

async fn messages_are_counted_from_the_newest_and_nothing_else_is<B: Backend>(backend: &B) {
    let (first, second) = (conversation(), conversation());
    let (chat, other) = (first.id, second.id);
    let store = store_with(backend, first).await;
    let mut tx = store.begin().await.unwrap();
    tx.insert_conversation(second).await.unwrap();
    assert_eq!(newest(&mut tx, chat).await, [None; 4]);
    let deleted = Entry {
        body: None,
        deleted_at: Some(at(9)),
        ..stored(chat, 2, EntryKind::Message)
    };
    for entry in [
        stored(chat, 1, EntryKind::Message),
        deleted,
        stored(chat, 3, EntryKind::Edit),
        stored(chat, 4, EntryKind::System),
        stored(chat, 5, EntryKind::Message),
        stored(chat, 6, EntryKind::Delete),
        stored(other, 7, EntryKind::Message),
    ] {
        tx.insert_entry(entry).await.unwrap();
    }
    assert_eq!(
        newest(&mut tx, chat).await,
        [Some(at(5)), Some(at(2)), Some(at(1)), None]
    );
    assert_eq!(
        newest(&mut tx, other).await,
        [Some(at(7)), None, None, None]
    );
    tx.rollback().await.unwrap();
}

/// Clocks of two servers differ: the order is that of `seq`, whatever the times say.
async fn the_order_is_that_of_the_log<B: Backend>(backend: &B) {
    let conversation = conversation();
    let chat = conversation.id;
    let store = store_with(backend, conversation).await;
    let mut tx = store.begin().await.unwrap();
    for (seq, seconds) in [(1, 30), (2, 10), (3, 10)] {
        let entry = Entry {
            server_ts: at(seconds),
            ..stored(chat, seq, EntryKind::Message)
        };
        tx.insert_entry(entry).await.unwrap();
    }
    assert_eq!(
        newest(&mut tx, chat).await,
        [Some(at(10)), Some(at(10)), Some(at(30)), None]
    );
    tx.rollback().await.unwrap();
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        messages_are_counted_from_the_newest_and_nothing_else_is,
        the_order_is_that_of_the_log,
    ]
}
