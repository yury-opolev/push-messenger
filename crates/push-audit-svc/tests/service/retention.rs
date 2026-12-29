//! Retention against PostgreSQL: deleted accounts, expiry of keys and hot rows, the days the
//! archive may delete, and what an export says of them.

use std::sync::Arc;

use chrono::{Duration, Utc};
use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit::record::{Day, Timestamp};
use push_audit::retention::Policy;
use push_audit::{AuditConfig, Retention, Segment};
use push_audit_svc::Trail;
use push_audit_svc::archive::finalize::manifest_name;
use push_audit_svc::erasure::pg::PgDataKeys;
use push_audit_svc::erasure::request::Eraser;
use push_audit_svc::erasure::{DataKeys, KeyState, Month};
use push_audit_svc::export::plan::{DayRange, plan};
use push_audit_svc::export::report::DayReport;
use push_audit_svc::export::source::{Combined, DaySource};
use push_audit_svc::export::{facts, plan::DayFacts};
use push_audit_svc::hot::HotMaintenance;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::query::Matcher;
use push_audit_svc::retention::{RetentionLoop, expired};
use push_audit_svc::sink::TrailStore;
use push_blob::keys::LocalKeyWrapper;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use crate::admin_pg::finalized_days;
use crate::common::{day, memory};
use crate::hot_fixture::finalized_days as fixture_days;
use crate::hot_world::HotWorld;
use crate::world::World;

pub fn retention(days: i64, deleted_account_days: i64) -> Retention {
    Retention {
        days: Some(days),
        deleted_account_days: Some(deleted_account_days),
        legal_hold: false,
    }
}

fn month_of(moment: chrono::DateTime<Utc>) -> Month {
    Month::of(Day(moment.date_naive()))
}

pub async fn tombstone(world: &World, subject: Uuid, deleted_ago: Duration) {
    sqlx::query("INSERT INTO messaging.known_user (user_id) VALUES ($1)")
        .bind(subject)
        .execute(&world.owner)
        .await
        .unwrap();
    sqlx::query("INSERT INTO messaging.deleted_user (user_id, deleted_at) VALUES ($1, $2)")
        .bind(subject)
        .bind(Utc::now() - deleted_ago)
        .execute(&world.owner)
        .await
        .unwrap();
}

/// Adds a hot row of `gone` that is 35 days old, and returns what maintains the hot store.
pub async fn old_hot_row(hot: &HotWorld, gone: Uuid) -> Arc<dyn HotMaintenance> {
    let row_day = Day((Utc::now() - Duration::days(35)).date_naive());
    let maintenance = hot.hot().await.maintenance();
    maintenance.ensure_days(row_day, row_day).await.unwrap();
    sqlx::query(
        "INSERT INTO audit.record (day, shard, seq, record_id, actor_id, kind, occurred_at, line) \
         VALUES ($1, 0, 1, $2, $3, 'message.sent', now(), '{}')",
    )
    .bind(row_day.0)
    .bind(Uuid::now_v7())
    .bind(gone)
    .execute(&hot.owner)
    .await
    .unwrap();
    maintenance
}

fn archive() -> TrailStore {
    TrailStore::new(Arc::new(object_store::memory::InMemory::new()))
}

#[tokio::test]
async fn a_tombstone_only_deletion_gets_the_deleted_account_period() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let wrapper = Arc::new(LocalKeyWrapper::from_keys([2; 32], None));
    let keys = Arc::new(PgDataKeys::new(&hot.connector(), &hot.roles, wrapper));
    let (gone, recent, live) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    tombstone(&world, gone, Duration::days(40)).await;
    tombstone(&world, recent, Duration::days(5)).await;
    let last_month = month_of(Utc::now() - Duration::days(35));
    let mut ids = Vec::new();
    for subject in [gone, recent, live] {
        ids.push(keys.current(subject, last_month).await.unwrap().0);
    }
    let row_day = Day((Utc::now() - Duration::days(35)).date_naive());
    let keeper = Keeper::new(
        hot.hot().await,
        Limits {
            days: 3,
            max_bytes: None,
        },
        std::time::Duration::from_secs(60),
        0,
    );
    let maintenance = keeper.hot().maintenance();
    maintenance.ensure_days(row_day, row_day).await.unwrap();
    sqlx::query(
        "INSERT INTO audit.record (day, shard, seq, record_id, actor_id, kind, occurred_at, line) \
         VALUES ($1, 0, 1, $2, $3, 'message.sent', now(), '{}')",
    )
    .bind(row_day.0)
    .bind(Uuid::now_v7())
    .bind(gone)
    .execute(&hot.owner)
    .await
    .unwrap();
    let trail = Trail::of(&AuditConfig::default());
    let pass = RetentionLoop {
        policy: Policy::new(&retention(365, 30)),
        shard: 0,
        archive: archive(),
        eraser: Some(Eraser::new(keys.clone(), trail)),
        hot: Some(maintenance),
    };
    let mut drain = world.drain().await;

    let first = pass.tick(&mut drain, Timestamp(Utc::now())).await.unwrap();
    let second = pass.tick(&mut drain, Timestamp(Utc::now())).await.unwrap();

    assert_eq!(first.merged, 2);
    assert_eq!(first.expired.key_months, 1);
    assert_eq!(
        first.expired.hot_rows, 0,
        "sealed rows are not deleted: their keys are"
    );
    assert_eq!(hot.rows().await, 1);
    assert!(matches!(
        keys.find(&ids[0]).await.unwrap(),
        KeyState::Destroyed { ref reason, .. } if reason == "retention_expired"
    ));
    for kept in &ids[1..] {
        assert!(matches!(keys.find(kept).await.unwrap(), KeyState::Live(_)));
    }
    assert_eq!((second.merged, second.expired.key_months), (0, 0));
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT source FROM messaging.audit_deleted_subject ORDER BY source")
            .fetch_all(&world.owner)
            .await
            .unwrap();
    assert_eq!(sources, ["tombstone", "tombstone"]);
    let destroyed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messaging.audit_outbox WHERE kind = 'keys.destroyed'",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(destroyed, 1, "queued once, not again by the second pass");
}

#[tokio::test]
async fn without_crypto_shredding_the_hot_rows_of_a_deleted_account_are_deleted() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let gone = Uuid::from_u128(1);
    tombstone(&world, gone, Duration::days(40)).await;
    let maintenance = old_hot_row(&hot, gone).await;
    let pass = RetentionLoop {
        policy: Policy::new(&retention(365, 30)),
        shard: 0,
        archive: archive(),
        eraser: None,
        hot: Some(maintenance),
    };

    let done = pass
        .tick(&mut world.drain().await, Timestamp(Utc::now()))
        .await
        .unwrap();

    assert_eq!(done.expired.hot_rows, 1);
    assert_eq!(hot.rows().await, 0);
}

#[tokio::test]
async fn a_mark_and_a_tombstone_of_one_account_keep_the_earlier_time() {
    let world = World::new().await;
    let subject = Uuid::from_u128(9);
    tombstone(&world, subject, Duration::days(10)).await;
    sqlx::query("INSERT INTO messaging.audit_deleted_account (user_id, marked_at) VALUES ($1, $2)")
        .bind(subject)
        .bind(Utc::now() - Duration::days(20))
        .execute(&world.owner)
        .await
        .unwrap();
    let mut connection = PgConnection::connect(&world.drain_url).await.unwrap();

    let merged = push_audit_svc::retention::subjects::merge(&mut connection)
        .await
        .unwrap();

    let (source, ago): (String, i64) = sqlx::query_as(
        "SELECT source, (extract(epoch FROM now() - deleted_at) / 86400)::bigint \
         FROM messaging.audit_deleted_subject",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(merged, 2);
    assert_eq!((source.as_str(), ago), ("mark", 20));
}

#[tokio::test]
async fn days_are_marked_once_their_lock_is_over_and_never_under_a_hold() {
    let world = World::new().await;
    let memory = memory();
    let (mut drain, _archive) = finalized_days(&world, &memory).await;
    let now = Timestamp("2026-12-30T00:00:00Z".parse().unwrap());
    let held = Policy::new(&Retention {
        legal_hold: true,
        ..retention(3, 3)
    });
    let policy = Policy::new(&retention(3, 3));

    let under_hold = expired::mark(&mut drain, 0, &held, now).await.unwrap();
    let marked = expired::mark(&mut drain, 0, &policy, now).await.unwrap();
    let again = expired::mark(&mut drain, 0, &policy, now).await.unwrap();

    assert_eq!((under_hold, marked, again), (0, 7, 0));
    let mut connection = PgConnection::connect(&world.drain_url).await.unwrap();
    let days = expired::all(&mut connection, 0).await.unwrap();
    assert_eq!(days.first(), Some(&day("2026-12-20")));
    assert_eq!(days.last(), Some(&day("2026-12-26")));
}

/// What an export says of 2026-12-20, whether or not the day is marked as expired.
async fn report_of_the_first_day(memory: &crate::common::Memory, expired: bool) -> DayReport {
    let range = DayRange {
        from: day("2026-12-20"),
        to: day("2026-12-20"),
    };
    let mut ledger = memory.ledger.clone();
    let hot = Arc::new(crate::export_source::FakeHot::default());
    let facts: DayFacts = facts::collect(&mut ledger, hot.as_ref(), 0, range, day("2026-12-23"))
        .await
        .unwrap();
    let plans = plan(range, &facts);
    let query = crate::export_source::query("2026-12-20", "2026-12-20", None);
    let marked = expired.then(|| day("2026-12-20")).into_iter().collect();
    let mut source =
        Combined::new(memory.stores.clone(), Box::new(ledger), hot, 0).with_expired(marked);
    let outcome = source
        .day(&plans[0], &mut Matcher::new(&query))
        .await
        .unwrap();
    outcome.report
}

fn manifest_path() -> Path {
    let segment = Segment {
        day: day("2026-12-20"),
        shard: 0,
    };
    Path::from(manifest_name(segment, 1))
}

#[tokio::test]
async fn an_expired_day_whose_objects_are_gone_is_reported_as_expired_not_as_unverified() {
    let fixture = fixture_days().await;
    let memory = &fixture.memory;
    memory.locked.delete(&manifest_path()).await.unwrap();

    let unmarked = report_of_the_first_day(memory, false).await;
    let marked = report_of_the_first_day(memory, true).await;

    assert_eq!(unmarked.gap, Some("unverified"));
    assert_eq!(marked.gap, Some("expired"));
    assert!(marked.is_complete());
}

#[tokio::test]
async fn an_expired_day_with_a_tampered_object_is_still_unverified() {
    let fixture = fixture_days().await;
    let memory = &fixture.memory;
    memory
        .locked
        .put(&manifest_path(), "not the manifest".into())
        .await
        .unwrap();

    let marked = report_of_the_first_day(memory, true).await;

    assert_eq!(marked.gap, Some("unverified"));
    assert!(!marked.is_complete());
}
