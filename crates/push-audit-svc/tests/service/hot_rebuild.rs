//! Loading finalized days into the hot store, and loading them again after a loss. The checks
//! take the hot store, so PostgreSQL and Azure Table Storage face the same ones.

use std::future::Future;
use std::time::Duration;

use bytes::Bytes;
use object_store::ObjectStoreExt;
use object_store::path::Path;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::load::load_day;
use push_audit_svc::hot::{Hot, Query};

use crate::common::{day, names};
use crate::hot_fixture::{Fixture, finalized_days};
use crate::hot_world::HotWorld;

const KEPT: Limits = Limits {
    days: 5,
    max_bytes: None,
};

const DAYS: [&str; 3] = ["2026-12-20", "2026-12-21", "2026-12-22"];

fn keeper(hot: &Hot) -> Keeper {
    Keeper::new(hot.clone(), KEPT, Duration::ZERO, 0)
}

/// Every line of the hot store's three days, in chain order.
async fn stored(hot: &Hot) -> Vec<String> {
    let mut lines = Vec::new();
    for target in DAYS {
        lines.extend(hot.reader().day_lines(day(target), 0).await.unwrap());
    }
    lines
}

/// Every line of the archive's finalized days, in chain order.
async fn archived(fixture: &Fixture) -> Vec<String> {
    let mut ledger = fixture.memory.ledger.clone();
    let all = Query {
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
    let world = HotWorld::new().await;
    dropped_days_load_again(world.hot().await, world.wipe()).await;
}

/// Days that were lost from the hot store load again from the archive. `wipe` loses them.
pub async fn dropped_days_load_again(hot: Hot, wipe: impl Future<Output = ()>) {
    let fixture = finalized_days().await;
    let keeper = keeper(&hot);
    let mut ledger = fixture.memory.ledger.clone();
    let today = day("2026-12-23");

    keeper
        .tick(&mut ledger, &fixture.memory.stores, today)
        .await
        .unwrap();
    let first = stored(&hot).await;
    wipe.await;
    assert!(stored(&hot).await.is_empty());
    keeper
        .tick(&mut ledger, &fixture.memory.stores, today)
        .await
        .unwrap();

    let archived = archived(&fixture).await;
    assert_eq!(archived.len(), fixture.counts.iter().sum::<usize>());
    assert_eq!(first, archived);
    assert_eq!(stored(&hot).await, archived);
    let days = keeper.hot().maintenance().days().await.unwrap();
    let marked = days.iter().filter(|day| day.manifest.is_some()).count();
    assert_eq!(marked, 3);
}

#[tokio::test]
async fn a_tampered_object_stops_the_load_before_its_marker_and_its_lines() {
    let world = HotWorld::new().await;
    a_tampered_object_stops_the_load(world.hot().await).await;
}

/// A tampered object stops the load before its marker, and before its lines count.
pub async fn a_tampered_object_stops_the_load(hot: Hot) {
    let fixture = finalized_days().await;
    let keeper = keeper(&hot);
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
    let markers = hot
        .reader()
        .loaded_days(day(DAYS[0]), day(DAYS[2]))
        .await
        .unwrap();
    let marked: Vec<String> = markers
        .iter()
        .map(|marked| marked.day.to_string())
        .collect();
    assert_eq!(marked, ["2026-12-20"]);
    let mut with_lines = Vec::new();
    for target in DAYS {
        if !hot
            .reader()
            .day_lines(day(target), 0)
            .await
            .unwrap()
            .is_empty()
        {
            with_lines.push(target);
        }
    }
    assert_eq!(with_lines, ["2026-12-20"]);
}

#[tokio::test]
async fn lines_a_fenced_drainer_fed_late_do_not_survive_the_load_of_their_day() {
    let world = HotWorld::new().await;
    fenced_lines_do_not_survive(world.hot().await).await;
}

/// Lines that a fenced drainer fed late do not survive the load of their day.
pub async fn fenced_lines_do_not_survive(hot: Hot) {
    let fixture = finalized_days().await;
    let keeper = keeper(&hot);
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

    assert_eq!(stored(&hot).await, archived(&fixture).await);
}

#[tokio::test]
async fn a_day_that_another_loader_holds_is_skipped_and_loads_once_it_is_free() {
    let world = HotWorld::new().await;
    a_held_day_is_skipped(world.hot().await).await;
}

/// A day that another loader holds is skipped, and loads once it is free.
pub async fn a_held_day_is_skipped(hot: Hot) {
    let fixture = finalized_days().await;
    let target = day("2026-12-21");
    hot.maintenance().ensure_days(target, target).await.unwrap();
    let mut ledger = fixture.memory.ledger.clone();
    let recorded = ledger.finalized_day(0, target).await.unwrap().unwrap();
    let stores = &fixture.memory.stores;

    let held = hot
        .maintenance()
        .try_lock_day(target)
        .await
        .unwrap()
        .unwrap();
    let busy = hot.maintenance().try_lock_day(target).await.unwrap();
    let skipped = load_day(stores, &recorded, &hot).await.unwrap();
    drop(held);
    let loaded = loop {
        if let Some(loaded) = load_day(stores, &recorded, &hot).await.unwrap() {
            break loaded;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert!(busy.is_none());
    assert_eq!(skipped, None);
    assert_eq!(loaded, u64::try_from(fixture.counts[1]).unwrap());
}

#[tokio::test]
async fn two_loaders_of_one_day_leave_it_whole() {
    let world = HotWorld::new().await;
    two_loaders_leave_the_day_whole(world.hot().await).await;
}

/// Two loaders of one day leave it whole.
pub async fn two_loaders_leave_the_day_whole(hot: Hot) {
    let fixture = finalized_days().await;
    let target = day("2026-12-21");
    hot.maintenance().ensure_days(target, target).await.unwrap();
    let mut ledger = fixture.memory.ledger.clone();
    let recorded = ledger.finalized_day(0, target).await.unwrap().unwrap();
    let stores = &fixture.memory.stores;

    let (first, second) = tokio::join!(
        load_day(stores, &recorded, &hot),
        load_day(stores, &recorded, &hot)
    );

    first.unwrap();
    second.unwrap();
    let lines = hot.reader().day_lines(target, 0).await.unwrap();
    assert_eq!(lines.len(), fixture.counts[1]);
    let days = hot.maintenance().days().await.unwrap();
    assert!(
        days.iter()
            .any(|hot| hot.day == target && hot.manifest.is_some())
    );
}
