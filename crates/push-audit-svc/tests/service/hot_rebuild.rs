//! Loading finalized days into the hot store, and loading them again after a loss.

use std::time::Duration;

use bytes::Bytes;
use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit_svc::hot::keeper::{Keeper, Limits};

use crate::common::{day, names};
use crate::hot_fixture::finalized_days;
use crate::hot_world::HotWorld;

const KEPT: Limits = Limits {
    days: 5,
    max_bytes: None,
};

async fn keeper(world: &HotWorld) -> Keeper {
    Keeper::new(world.hot().await, KEPT, Duration::ZERO, 0)
}

/// Every line of the hot store, in chain order.
async fn stored(world: &HotWorld) -> Vec<String> {
    sqlx::query_scalar("SELECT line FROM audit.record ORDER BY day, shard, seq")
        .fetch_all(&world.owner)
        .await
        .unwrap()
}

/// Every line of the archive's finalized days, in chain order.
async fn archived(fixture: &crate::hot_fixture::Fixture) -> Vec<String> {
    let mut ledger = fixture.memory.ledger.clone();
    let all = push_audit_svc::hot::Query {
        from: day("2026-12-20"),
        to: day("2026-12-22"),
        conversation: None,
        actor: None,
    };
    push_audit_svc::hot::archive_query::scan(&fixture.memory.stores, &mut ledger, 0, &all)
        .await
        .unwrap()
}

#[tokio::test]
async fn days_dropped_from_the_hot_store_are_loaded_again_from_the_archive() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let keeper = keeper(&world).await;
    let mut ledger = fixture.memory.ledger.clone();
    let today = day("2026-12-23");

    keeper
        .tick(&mut ledger, &fixture.memory.stores, today)
        .await
        .unwrap();
    let first = stored(&world).await;
    world.wipe().await;
    assert_eq!(world.rows().await, 0);
    keeper
        .tick(&mut ledger, &fixture.memory.stores, today)
        .await
        .unwrap();

    let archived = archived(&fixture).await;
    assert_eq!(archived.len(), fixture.counts.iter().sum::<usize>());
    assert_eq!(first, archived);
    assert_eq!(stored(&world).await, archived);
    let days = keeper.hot().maintenance().days().await.unwrap();
    let marked = days.iter().filter(|day| day.manifest.is_some()).count();
    assert_eq!(marked, 3);
}

#[tokio::test]
async fn a_tampered_object_stops_the_load_before_its_marker_and_its_lines() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let keeper = keeper(&world).await;
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    let object = names(&stores.locked, "days/0/2026-12-21").await.remove(0);
    let path = Path::from(object.as_str());
    fixture
        .memory
        .locked
        .put(&path, Bytes::from_static(b"tampered").into())
        .await
        .unwrap();

    let loaded = keeper.tick(&mut ledger, stores, day("2026-12-23")).await;

    assert!(loaded.is_err());
    let markers: Vec<String> =
        sqlx::query_scalar("SELECT day::text FROM audit.loaded_day ORDER BY day")
            .fetch_all(&world.owner)
            .await
            .unwrap();
    assert_eq!(markers, ["2026-12-20"]);
    let rows: Vec<String> = sqlx::query_scalar("SELECT DISTINCT day::text FROM audit.record")
        .fetch_all(&world.owner)
        .await
        .unwrap();
    assert_eq!(rows, ["2026-12-20"]);
}

#[tokio::test]
async fn lines_a_fenced_drainer_fed_late_do_not_survive_the_load_of_their_day() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let keeper = keeper(&world).await;
    let hot = keeper.hot();
    let stale = day("2026-12-21");
    hot.maintenance().ensure_days(stale, stale).await.unwrap();
    hot.writer()
        .insert(&crate::hot_store::day_lines("2026-12-21", 2))
        .await
        .unwrap();
    let mut ledger = fixture.memory.ledger.clone();

    keeper
        .tick(&mut ledger, &fixture.memory.stores, day("2026-12-23"))
        .await
        .unwrap();

    assert_eq!(stored(&world).await, archived(&fixture).await);
}
