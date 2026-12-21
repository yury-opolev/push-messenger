//! The lock of each archive object. The bucket's default retention can change after the start,
//! so each object of a day must be retained for the retention before the ledger records the
//! day and its staged parts go. A short retention in compliance mode is extended in place. The
//! bucket here is a stand-in that keeps objects under one prefix for 30 days and the others for
//! 400, unless a retention was extended; it proves nothing about any provider's WORM storage.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use futures_util::TryStreamExt;
use object_store::ObjectStore;
use object_store::memory::InMemory;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::sink::bucket::{
    Change, Extension, LockSettings, ObjectVersion, Provider, Retention, VersionDelete,
    VersionedBucket,
};
use push_audit_svc::sink::{SinkError, TrailStore};

use crate::common::{Memory, at, day, memory, names, queued, resume};

/// A bucket whose every object has one version, retained in compliance mode from now: 30 days
/// under `short`, 400 days elsewhere, unless its retention was extended. It extends a retention
/// only when `extends` is set.
#[derive(Debug)]
struct Retained {
    objects: Arc<InMemory>,
    short: &'static str,
    extends: bool,
    extended: Mutex<BTreeMap<String, DateTime<Utc>>>,
}

#[async_trait]
impl VersionedBucket for Retained {
    fn provider(&self) -> Provider {
        Provider::S3
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let listed: Vec<_> = self.objects.list(None).try_collect().await?;
        let own = listed
            .into_iter()
            .filter(|meta| meta.location.as_ref().starts_with(prefix));
        let versions = own.map(|meta| ObjectVersion {
            name: meta.location.to_string(),
            version: "1".into(),
            delete_marker: false,
            written: Some(meta.last_modified),
            tier: None,
            size: None,
        });
        Ok(versions.collect())
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        Ok(LockSettings::ObjectLock(None))
    }

    async fn delete_current(&self, _: &str) -> Result<Change, SinkError> {
        Ok(Change::Refused)
    }

    async fn replace(&self, _: &str, _: Vec<u8>) -> Result<Change, SinkError> {
        Ok(Change::Refused)
    }

    async fn retention(&self, name: &str, _: &str) -> Result<Option<Retention>, SinkError> {
        let extended = self.extended.lock().unwrap().get(name).copied();
        let days = match name.starts_with(self.short) {
            true => 30,
            false => 400,
        };
        Ok(Some(Retention {
            mode: "COMPLIANCE".into(),
            retain_until: extended.unwrap_or_else(|| Utc::now() + Duration::days(days)),
        }))
    }

    async fn extend_retention(
        &self,
        name: &str,
        _: &str,
        until: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        if !self.extends {
            return Ok(Extension::Refused);
        }
        self.extended.lock().unwrap().insert(name.into(), until);
        Ok(Extension::Extended)
    }

    async fn delete_version(&self, _: &str, _: &str) -> Result<VersionDelete, SinkError> {
        Ok(VersionDelete::Refused)
    }
}

/// The archive of `memory`, which keeps objects under `short` too briefly, and requires 365 days.
fn retained(memory: &Memory, short: &'static str, extends: bool) -> (TrailStore, Arc<Retained>) {
    let bucket = Arc::new(Retained {
        objects: memory.locked.clone(),
        short,
        extends,
        extended: Mutex::default(),
    });
    let store = TrailStore::versioned(memory.locked.clone(), bucket.clone()).requiring_lock(365);
    (store, bucket)
}

#[tokio::test]
async fn an_object_retained_too_briefly_stops_finalize_before_the_ledger_and_staging() {
    let mut memory = memory();
    memory.stores.locked = retained(&memory, "", false).0;
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();

    let refused = archive
        .roll(&mut ledger, day("2026-12-21"))
        .await
        .unwrap_err();

    assert!(
        matches!(refused, ArchiveError::Sink(SinkError::Unlocked { .. })),
        "{refused}"
    );
    assert!(
        refused.to_string().contains("s3:PutObjectRetention"),
        "{refused}"
    );
    let finalized = ledger.finalized_day(0, day("2026-12-20")).await.unwrap();
    assert!(finalized.is_none());
    assert!(!names(&memory.stores.staging, "staging").await.is_empty());

    memory.stores.locked = retained(&memory, "none/", false).0;
    resume(&memory.stores, &mut ledger, "2026-12-21", 2).await;
    let finalized = ledger.finalized_day(0, day("2026-12-20")).await.unwrap();
    assert!(finalized.is_some());
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
}

#[tokio::test]
async fn a_restart_extends_a_short_commit_marker_or_stops_naming_it_and_the_right() {
    let mut memory = memory();
    memory.stores.locked = retained(&memory, "none/", false).0;
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();

    memory.stores.locked = retained(&memory, "committed/", false).0;
    let stopped = Recovery::find(memory.stores.clone(), &mut ledger, 0, 2).await;
    let stopped = stopped.err().unwrap().to_string();
    assert!(stopped.contains("committed/0/2026-12-20.json"), "{stopped}");
    assert!(stopped.contains("s3:PutObjectRetention"), "{stopped}");

    let (store, bucket) = retained(&memory, "committed/", true);
    memory.stores.locked = store;
    resume(&memory.stores, &mut ledger, "2026-12-21", 3).await;
    let extended = bucket.extended.lock().unwrap().clone();
    assert!(
        extended.contains_key("committed/0/2026-12-20.json"),
        "{extended:?}"
    );
}

#[tokio::test]
async fn finalizations_that_fail_under_new_generations_hold_no_version_pins() {
    let mut memory = memory();
    memory.stores.locked = retained(&memory, "", false).0;
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    archive
        .append(queued(1..3), at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    assert!(archive.roll(&mut ledger, day("2026-12-21")).await.is_err());

    for generation in 2..6 {
        let found = Recovery::find(memory.stores.clone(), &mut ledger, 0, generation).await;
        let recovery = found.unwrap();
        for part in recovery.chained() {
            ledger.acknowledge(&part, generation).await.unwrap();
        }
        let resumed = recovery.resume(&mut ledger, day("2026-12-21")).await;
        assert!(resumed.is_err(), "generation {generation} finalized");
    }

    assert_eq!(memory.stores.locked.pins_held(), 0);
    let finalized = ledger.finalized_day(0, day("2026-12-20")).await.unwrap();
    assert!(finalized.is_none());
}
