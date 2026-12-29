//! A pass whose archive refuses to clear a legal hold: everything else in the pass still runs.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use push_audit::record::Timestamp;
use push_audit::retention::Policy;
use push_audit_svc::retention::RetentionLoop;
use push_audit_svc::sink::bucket::{
    Change, Extension, LockSettings, ObjectVersion, Provider, Retention, VersionDelete,
};
use push_audit_svc::sink::{LegalHold, SinkError, TrailStore, VersionedBucket};

use crate::admin_pg::finalized_days;
use crate::common::memory;
use crate::hot_world::HotWorld;
use crate::retention::{old_hot_row, retention, tombstone};
use crate::world::World;

const HELD: &str = "days/0/2026-12-20/part-0";

/// An Azure container with one held object, whose hold push-audit may read but not clear.
#[derive(Debug)]
struct Refusing;

fn unasked<T>() -> Result<T, SinkError> {
    Err(SinkError::Request("the pass does not ask for this".into()))
}

#[async_trait::async_trait]
impl VersionedBucket for Refusing {
    fn provider(&self) -> Provider {
        Provider::Azure
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let held = HELD.starts_with(prefix).then(|| ObjectVersion {
            name: HELD.into(),
            version: "1".into(),
            delete_marker: false,
            written: None,
            tier: None,
            size: None,
        });
        Ok(held.into_iter().collect())
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        unasked()
    }

    async fn retention(&self, _: &str, _: &str) -> Result<Option<Retention>, SinkError> {
        unasked()
    }

    async fn delete_current(&self, _: &str) -> Result<Change, SinkError> {
        unasked()
    }

    async fn replace(&self, _: &str, _: Vec<u8>) -> Result<Change, SinkError> {
        unasked()
    }

    async fn extend_retention(
        &self,
        _: &str,
        _: &str,
        _: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        unasked()
    }

    async fn delete_version(&self, _: &str, _: &str) -> Result<VersionDelete, SinkError> {
        unasked()
    }
}

#[async_trait::async_trait]
impl LegalHold for Refusing {
    async fn set_hold(&self, name: &str, _: &str, _: bool) -> Result<(), SinkError> {
        Err(SinkError::HoldRefused {
            name: name.into(),
            answer: "HTTP 403: AuthorizationPermissionMismatch".into(),
            right: Provider::Azure.hold_right(),
        })
    }

    async fn held(&self, _: &str, _: &str) -> Result<bool, SinkError> {
        Ok(true)
    }
}

fn refusing_archive() -> TrailStore {
    let objects = Arc::new(object_store::memory::InMemory::new());
    TrailStore::versioned(objects, Arc::new(Refusing)).with_holder(Arc::new(Refusing))
}

#[tokio::test]
async fn expiry_and_the_marks_go_on_when_a_hold_cannot_be_cleared() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let gone = uuid::Uuid::from_u128(1);
    tombstone(&world, gone, Duration::days(40)).await;
    let maintenance = old_hot_row(&hot, gone).await;
    let (mut drain, _archive) = finalized_days(&world, &memory()).await;
    sqlx::query("INSERT INTO messaging.audit_hold_state (held, updated_at) VALUES (false, now())")
        .execute(&world.owner)
        .await
        .unwrap();
    let pass = RetentionLoop {
        policy: Policy::new(&retention(3, 3)),
        shard: 0,
        archive: refusing_archive(),
        eraser: None,
        hot: Some(maintenance),
    };
    let now = Timestamp("2026-12-30T00:00:00Z".parse().unwrap());

    let done = pass.tick(&mut drain, now).await.unwrap();

    assert_eq!((done.expired.hot_rows, done.days_marked), (1, 7));
    let refused = done.hold_refused.expect("the refusal is reported");
    for part in [HELD, "HTTP 403", "immutableStorage/runAsSuperUser/action"] {
        assert!(refused.contains(part), "{refused}");
    }
    let through: Option<chrono::NaiveDate> =
        sqlx::query_scalar("SELECT swept_through FROM messaging.audit_hold_state")
            .fetch_one(&world.owner)
            .await
            .unwrap();
    assert_eq!(through, None, "the next pass tries the same day again");
}

#[tokio::test]
async fn a_hold_that_cannot_be_set_still_stops_the_pass() {
    let world = World::new().await;
    let mut held = retention(3, 3);
    held.legal_hold = true;
    let pass = RetentionLoop {
        policy: Policy::new(&held),
        shard: 0,
        archive: refusing_archive(),
        eraser: None,
        hot: None,
    };

    let refused = pass
        .tick(&mut world.drain().await, Timestamp(Utc::now()))
        .await
        .unwrap_err();

    assert!(refused.to_string().contains("runAsSuperUser"), "{refused}");
}
