//! The lock of each archive object. The bucket's default retention can change after the start,
//! so each object of a day must be retained for the retention before the ledger records the
//! day and its staged parts go. The bucket here is a stand-in that reports one retention for
//! every object; it proves nothing about any provider's WORM storage.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use futures_util::TryStreamExt;
use object_store::ObjectStore;
use object_store::memory::InMemory;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::sink::bucket::{
    LockConfiguration, ObjectVersion, Retention, VersionDelete, VersionedBucket,
};
use push_audit_svc::sink::{SinkError, TrailStore};

use crate::common::{Memory, at, day, memory, names, queued, resume};

/// A bucket whose every object has one version, retained in compliance mode for `days` from
/// now.
#[derive(Debug)]
struct Retained {
    objects: Arc<InMemory>,
    days: i64,
}

#[async_trait]
impl VersionedBucket for Retained {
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
        });
        Ok(versions.collect())
    }

    async fn lock_configuration(&self) -> Result<Option<LockConfiguration>, SinkError> {
        Ok(None)
    }

    async fn retention(&self, _: &str, _: &str) -> Result<Option<Retention>, SinkError> {
        Ok(Some(Retention {
            mode: "COMPLIANCE".into(),
            retain_until: Utc::now() + Duration::days(self.days),
        }))
    }

    async fn delete_version(&self, _: &str, _: &str) -> Result<VersionDelete, SinkError> {
        Ok(VersionDelete::Refused)
    }
}

/// The archive of `memory`, whose objects are retained for `days`, required to keep them 365.
fn retained(memory: &Memory, days: i64) -> TrailStore {
    let bucket = Retained {
        objects: memory.locked.clone(),
        days,
    };
    TrailStore::versioned(memory.locked.clone(), Arc::new(bucket)).requiring_lock(365)
}

#[tokio::test]
async fn an_object_retained_too_briefly_stops_finalize_before_the_ledger_and_staging() {
    let mut memory = memory();
    memory.stores.locked = retained(&memory, 30);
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
        refused
            .to_string()
            .contains("default retention may have changed")
    );
    let finalized = ledger.finalized_day(0, day("2026-12-20")).await.unwrap();
    assert!(finalized.is_none());
    assert!(!names(&memory.stores.staging, "staging").await.is_empty());

    memory.stores.locked = retained(&memory, 400);
    resume(&memory.stores, &mut ledger, "2026-12-21", 2).await;
    let finalized = ledger.finalized_day(0, day("2026-12-20")).await.unwrap();
    assert!(finalized.is_some());
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
}
