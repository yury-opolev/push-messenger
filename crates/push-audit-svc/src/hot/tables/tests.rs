//! The hot store over tables, against a table service in memory.

mod lock;
mod read;
mod review;
mod write;

use std::sync::Arc;

use chrono::Utc;
use object_store::memory::InMemory;
use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, ActorKind, AuditRecord, Body, Day, Member, Payload, Timestamp};
use push_audit::{ChainWriter, Hash, Segment};
use push_blob::keys::LocalKeyWrapper;
use uuid::Uuid;

use super::TableHot;
use super::memory::MemoryTables;
use crate::archive::Stores;
use crate::hot::{DayLock, HotLine, LoadedDay};
use crate::sink::TrailStore;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn id(number: u128) -> Uuid {
    Uuid::from_u128(number)
}

fn stores() -> Stores {
    Stores {
        locked: TrailStore::new(Arc::new(InMemory::new())),
        staging: TrailStore::new(Arc::new(InMemory::new())),
        keys: Arc::new(LocalKeyWrapper::from_keys([5; 32], None)),
    }
}

/// A hot store on `tables`. Two of them on one service stand for two processes.
fn hot_on(tables: &Arc<MemoryTables>) -> TableHot {
    renewing_every(tables, super::lease::RENEW_EVERY)
}

/// A hot store that renews the leases it holds every `renew_every`.
fn renewing_every(tables: &Arc<MemoryTables>, renew_every: std::time::Duration) -> TableHot {
    TableHot {
        store: tables.clone(),
        stores: stores(),
        held: Default::default(),
        renew_every,
    }
}

fn rig() -> (Arc<MemoryTables>, TableHot) {
    let tables = Arc::new(MemoryTables::new());
    let hot = hot_on(&tables);
    (tables, hot)
}

fn person(number: u128) -> Member {
    Member {
        id: id(number),
        kind: ActorKind::Person,
        role: None,
    }
}

/// The lines of one day's chain, one for each call of [`Chain::push`].
struct Chain(ChainWriter);

impl Chain {
    fn new(day_text: &str) -> Chain {
        let segment = Segment {
            day: day(day_text),
            shard: 0,
        };
        Chain(ChainWriter::new(segment, Hash::ZERO))
    }

    /// A line of `actor` in `conversation`, with the members listed when given.
    fn push(
        &mut self,
        actor: u128,
        conversation: Option<u128>,
        members: Option<&[u128]>,
    ) -> HotLine {
        let record = AuditRecord {
            id: Uuid::now_v7(),
            occurred_at: Timestamp(Utc::now()),
            client_ts: None,
            actor: Actor::person(id(actor)),
            conversation_id: conversation.map(id),
            members_at_time: members.map(|members| members.iter().copied().map(person).collect()),
            correlation: None,
            config_version: "0".repeat(64),
            policy_version: None,
            body: Body::Plain(Payload::OptOutChanged(OptOutChanged {
                subject: id(actor),
                opted_out: true,
            })),
        };
        let line = self.0.append(record, Timestamp(Utc::now())).unwrap();
        HotLine::try_from(&line).unwrap()
    }
}

/// Today. The tables of a month go with its last day once the month is over, so a test that
/// looks at what a drop leaves needs a day of this month.
fn day_of_this_month() -> String {
    Utc::now().date_naive().to_string()
}

fn loaded(target: Day, records: usize) -> LoadedDay {
    LoadedDay {
        day: target,
        shard: 0,
        manifest: Hash([4; 32]),
        records: records as u64,
        rehydrated_until: None,
    }
}

/// Loads `lines` into `target` as a loader does: lock, reset, insert, mark.
async fn load(hot: &TableHot, target: &str, lines: &[HotLine]) -> DayLock {
    use crate::hot::{HotMaintenance, HotWriter};
    let day = day(target);
    hot.ensure_days(day, day).await.unwrap();
    let lock = hot.try_lock_day(day).await.unwrap().unwrap();
    hot.reset_day(day).await.unwrap();
    hot.insert(lines).await.unwrap();
    hot.mark_loaded(&loaded(day, lines.len())).await.unwrap();
    lock
}
