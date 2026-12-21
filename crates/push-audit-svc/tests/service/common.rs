//! Records, stores and archive readers shared by the tests.

use std::sync::Arc;

use object_store::memory::InMemory;
use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, AuditRecord, Body, Day, Payload, Timestamp};
use push_audit::{ArchiveDay, ArchiveObject, Manifest};
use push_audit_svc::archive::finalize::{manifest_name, read_manifest};
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::sealed::open;
use push_audit_svc::archive::{Archive, Queued, Stores};
use push_audit_svc::sink::TrailStore;
use push_blob::keys::LocalKeyWrapper;
use uuid::Uuid;

/// Stores in memory, with handles that reach past the store's create-only rule.
pub struct Memory {
    pub stores: Stores,
    pub locked: Arc<InMemory>,
    pub staging: Arc<InMemory>,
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
    }
}

/// The archive as drain `generation` finds and resumes it on `today`.
pub async fn resume(stores: &Stores, today: &str, generation: i64) -> Archive {
    let recovery = Recovery::find(stores.clone(), 0, generation).await.unwrap();
    recovery.resume(day(today)).await.unwrap()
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

/// The finalized days `from` to `to` of shard 0, read back and opened.
pub async fn finalized(stores: &Stores, from: Day, to: Day) -> Vec<ArchiveDay> {
    let mut days = Vec::new();
    let mut next = Some(from);
    while let Some(day) = next.filter(|day| *day <= to) {
        let manifest = manifest(stores, day)
            .await
            .expect("a manifest for every day");
        let mut objects = Vec::new();
        for listed in &manifest.objects {
            let sealed = stores.locked.read(&listed.name).await.unwrap().unwrap();
            let opened = open(stores.keys.as_ref(), &sealed, &listed.name).await;
            let text = opened.unwrap().text;
            objects.push(ArchiveObject {
                name: listed.name.clone(),
                text,
            });
        }
        days.push(ArchiveDay { manifest, objects });
        next = day.next();
    }
    days
}

pub async fn manifest(stores: &Stores, day: Day) -> Option<Manifest> {
    let name = manifest_name(push_audit::Segment { day, shard: 0 });
    read_manifest(&stores.locked, &name).await.unwrap()
}
