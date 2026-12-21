//! Records, stores, a ledger in memory and archive readers shared by the tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use object_store::memory::InMemory;
use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, AuditRecord, Body, Day, Payload, Timestamp};
use push_audit::{ArchiveDay, Manifest, Segment};
use push_audit_svc::archive::finalize::official;
use push_audit_svc::archive::ledger::{ChainStart, FinalizedDay, Ledger, PartAck};
use push_audit_svc::archive::objects::read_object;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::staging;
use push_audit_svc::archive::{Archive, ArchiveError, Queued, Stores};
use push_audit_svc::sink::TrailStore;
use push_blob::keys::LocalKeyWrapper;
use uuid::Uuid;

/// Stores and a ledger in memory, with handles that reach past the store's create-only rule.
pub struct Memory {
    pub stores: Stores,
    pub locked: Arc<InMemory>,
    pub staging: Arc<InMemory>,
    pub ledger: MemoryLedger,
}

pub fn memory() -> Memory {
    let locked = Arc::new(InMemory::new());
    let staging = Arc::new(InMemory::new());
    Memory {
        stores: Stores {
            locked: TrailStore::new(locked.clone()),
            staging: TrailStore::new(staging.clone()),
            keys: Arc::new(LocalKeyWrapper::from_keys([5; 32], None)),
        },
        locked,
        staging,
        ledger: MemoryLedger::default(),
    }
}

/// The ledger's decisions without a database, and without the lease: every clone shares one
/// record of finalized days and acknowledged parts.
#[derive(Clone, Debug, Default)]
pub struct MemoryLedger {
    state: Arc<Mutex<LedgerState>>,
}

#[derive(Clone, Debug, Default)]
struct LedgerState {
    starts: BTreeMap<u32, ChainStart>,
    days: BTreeMap<(u32, Day), FinalizedDay>,
    acknowledged: BTreeSet<(u32, Day, String)>,
}

#[async_trait]
impl Ledger for MemoryLedger {
    async fn chain_start(&mut self, shard: u32) -> Result<Option<ChainStart>, ArchiveError> {
        Ok(self.state.lock().unwrap().starts.get(&shard).copied())
    }

    async fn start_chain(&mut self, start: ChainStart, _: i64) -> Result<ChainStart, ArchiveError> {
        let mut state = self.state.lock().unwrap();
        Ok(*state.starts.entry(start.shard).or_insert(start))
    }

    async fn acked_parts(&mut self, shard: u32) -> Result<Vec<(Day, String)>, ArchiveError> {
        let state = self.state.lock().unwrap();
        let of_shard = state
            .acknowledged
            .iter()
            .filter(|(acked, _, _)| *acked == shard);
        Ok(of_shard
            .map(|(_, day, part)| (*day, part.clone()))
            .collect())
    }

    async fn latest_day(&mut self, shard: u32) -> Result<Option<FinalizedDay>, ArchiveError> {
        let state = self.state.lock().unwrap();
        let mut days = state.days.values().filter(|day| day.shard == shard);
        Ok(days.next_back().cloned())
    }

    async fn finalized_day(
        &mut self,
        shard: u32,
        day: Day,
    ) -> Result<Option<FinalizedDay>, ArchiveError> {
        Ok(self.state.lock().unwrap().days.get(&(shard, day)).cloned())
    }

    async fn acknowledge(&mut self, part: &PartAck, _: i64) -> Result<(), ArchiveError> {
        let mut state = self.state.lock().unwrap();
        match state.days.get(&(part.shard, part.day)) {
            Some(day) if !day.parts.contains(&part.name) => {
                Err(ArchiveError::Refused(part.name.clone()))
            }
            Some(_) => Ok(()),
            None => {
                let key = (part.shard, part.day, part.name.clone());
                state.acknowledged.insert(key);
                Ok(())
            }
        }
    }

    async fn finalize(&mut self, day: &FinalizedDay) -> Result<(), ArchiveError> {
        let mut state = self.state.lock().unwrap();
        if let Some(recorded) = state.days.get(&(day.shard, day.day)) {
            return match recorded.manifest == day.manifest {
                true => Ok(()),
                false => Err(ArchiveError::Differs(day.day.to_string())),
            };
        }
        let of_day = |(shard, acked_day, _): &&(u32, Day, String)| {
            (*shard, *acked_day) == (day.shard, day.day)
        };
        let acknowledged: Vec<String> = state
            .acknowledged
            .iter()
            .filter(of_day)
            .map(|(_, _, part)| part.clone())
            .collect();
        if let Some(part) = acknowledged.iter().find(|part| !day.parts.contains(part)) {
            return Err(ArchiveError::Refused(part.clone()));
        }
        state
            .acknowledged
            .retain(|(shard, acked_day, _)| (*shard, *acked_day) != (day.shard, day.day));
        state.days.insert((day.shard, day.day), day.clone());
        Ok(())
    }
}

impl MemoryLedger {
    /// A copy of the ledger as it is now, as a restore of the database would bring back.
    pub fn snapshot(&self) -> MemoryLedger {
        let state = self.state.lock().unwrap().clone();
        MemoryLedger {
            state: Arc::new(Mutex::new(state)),
        }
    }
}

/// Finds the archive as drain `generation`, acknowledges what it found, and resumes on
/// `today`.
pub async fn resume(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    today: &str,
    generation: i64,
) -> Archive {
    let recovery = Recovery::find(stores.clone(), ledger, 0, generation)
        .await
        .unwrap();
    for part in recovery.chained() {
        ledger.acknowledge(&part, generation).await.unwrap();
    }
    recovery.resume(ledger, day(today)).await.unwrap()
}

/// The outbox rows of the parts that a recovery found.
pub fn rows(recovery: &Recovery) -> Vec<i64> {
    let parts = recovery.chained();
    parts.into_iter().flat_map(|part| part.outbox).collect()
}

/// The names of the objects of `store` under `prefix`.
pub async fn names(store: &TrailStore, prefix: &str) -> Vec<String> {
    store.list(prefix).await.unwrap()
}

pub fn day(text: &str) -> Day {
    text.parse().unwrap()
}

pub fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// A record about one account's opt-out, numbered by `subject`.
pub fn record(subject: u128) -> AuditRecord {
    AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: at("2026-12-20T09:00:00Z"),
        client_ts: None,
        actor: Actor::person(Uuid::from_u128(subject)),
        conversation_id: None,
        members_at_time: None,
        correlation: None,
        config_version: "0".repeat(64),
        policy_version: None,
        body: Body::Plain(Payload::OptOutChanged(OptOutChanged {
            subject: Uuid::from_u128(subject),
            opted_out: true,
        })),
    }
}

/// Outbox rows `ids`, each with its record.
pub fn queued(ids: std::ops::Range<i64>) -> Vec<Queued> {
    ids.map(|id| Queued {
        id,
        record: record(id.unsigned_abs().into()),
    })
    .collect()
}

/// The day that the ledger records as finalized, read back and verified.
pub async fn finalized_day(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    day: Day,
) -> Option<ArchiveDay> {
    let recorded = ledger.finalized_day(0, day).await.unwrap()?;
    let manifest = official(stores, &recorded).await.unwrap();
    let segment = Segment { day, shard: 0 };
    let mut objects = Vec::new();
    for listed in &manifest.objects {
        objects.push(read_object(stores, segment, &listed.name).await.unwrap());
    }
    Some(ArchiveDay { manifest, objects })
}

/// The record lines staged for today in shard 0, part by part.
pub async fn staged_lines(stores: &Stores) -> Result<Vec<String>, ArchiveError> {
    let segment = Segment {
        day: Timestamp(chrono::Utc::now()).day(),
        shard: 0,
    };
    let mut lines = Vec::new();
    for part in staging::read(stores, segment).await? {
        let text = staging::text(stores, segment, &part).await?;
        lines.extend(text.lines().map(str::to_string));
    }
    Ok(lines)
}

/// The finalized days `from` to `to` of shard 0.
pub async fn finalized(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    from: Day,
    to: Day,
) -> Vec<ArchiveDay> {
    let mut days = Vec::new();
    let mut next = Some(from);
    while let Some(day) = next.filter(|day| *day <= to) {
        let found = finalized_day(stores, ledger, day).await;
        days.push(found.expect("a finalized day for every day"));
        next = day.next();
    }
    days
}

/// The manifest that counts for `day`, if the day is finalized.
pub async fn manifest(stores: &Stores, ledger: &mut dyn Ledger, day: Day) -> Option<Manifest> {
    finalized_day(stores, ledger, day)
        .await
        .map(|day| day.manifest)
}
