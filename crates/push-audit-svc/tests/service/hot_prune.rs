//! The keeper's prune against PostgreSQL and a real chain of finalized days.

use std::time::Duration;

use push_audit::record::{Day, Timestamp};
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::load::{load_day, load_until};

use crate::common::day;
use crate::hot_fixture::{Fixture, finalized_days};
use crate::hot_world::HotWorld;

const TODAY: &str = "2026-12-23";

async fn kept(world: &HotWorld) -> Vec<String> {
    let days = world.hot().await.maintenance().days().await.unwrap();
    days.iter().map(|hot| hot.day.to_string()).collect()
}

async fn tick(world: &HotWorld, fixture: &Fixture, limits: Limits) -> Keeper {
    let keeper = Keeper::new(world.hot().await, limits, Duration::ZERO, 0);
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    keeper.tick(&mut ledger, stores, day(TODAY)).await.unwrap();
    keeper
}

/// Loads `day` as a keeper that looked back far enough would have.
async fn load(world: &HotWorld, fixture: &Fixture, target: Day) {
    let mut ledger = fixture.memory.ledger.clone();
    let recorded = ledger.finalized_day(0, target).await.unwrap().unwrap();
    let hot = world.hot().await;
    load_day(&fixture.memory.stores, &recorded, &hot)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_day_past_its_time_stays_until_it_is_loaded_from_its_manifest_and_then_goes() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    hot.maintenance()
        .ensure_days(day("2026-12-20"), day("2026-12-20"))
        .await
        .unwrap();
    let limits = Limits {
        days: 1,
        max_bytes: None,
    };

    tick(&world, &fixture, limits).await;
    let before = kept(&world).await;
    load(&world, &fixture, day("2026-12-20")).await;
    tick(&world, &fixture, limits).await;

    assert!(before.contains(&"2026-12-20".to_string()), "{before:?}");
    let after = kept(&world).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
    assert_eq!(
        world.rows().await,
        i64::try_from(fixture.counts[2]).unwrap()
    );
}

#[tokio::test]
async fn the_size_limit_drops_exactly_the_oldest_loaded_day() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let loose = Limits {
        days: 5,
        max_bytes: None,
    };
    let keeper = tick(&world, &fixture, loose).await;
    let days = keeper.hot().maintenance().days().await.unwrap();
    let total: u64 = days.iter().map(|hot| hot.bytes).sum();
    let tight = Limits {
        max_bytes: Some(total - days[0].bytes),
        ..loose
    };

    tick(&world, &fixture, tight).await;

    let after = kept(&world).await;
    assert_eq!(after.first().map(String::as_str), Some("2026-12-21"));
    assert_eq!(after.len(), days.len() - 1);
}

#[tokio::test]
async fn a_loan_stays_until_its_time_is_over_and_the_window_goes_on_around_it() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    let limits = Limits {
        days: 1,
        max_bytes: None,
    };
    let until = |text: &str| Some(Timestamp(text.parse().unwrap()));
    for (loaned, expires) in [
        ("2026-12-20", "2020-01-01T00:00:00Z"),
        ("2026-12-21", "2099-01-01T00:00:00Z"),
    ] {
        let recorded = ledger.finalized_day(0, day(loaned)).await.unwrap().unwrap();
        load_until(stores, &recorded, &hot, until(expires))
            .await
            .unwrap();
    }

    tick(&world, &fixture, limits).await;

    let after = kept(&world).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-21".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
}

#[tokio::test]
async fn an_expired_loan_is_dropped_only_if_it_is_still_expired_when_the_drop_runs() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    let until = |text: &str| Some(Timestamp(text.parse().unwrap()));
    for (loaned, expires) in [
        ("2026-12-20", "2020-01-01T00:00:00Z"),
        ("2026-12-21", "2099-01-01T00:00:00Z"),
    ] {
        let recorded = ledger.finalized_day(0, day(loaned)).await.unwrap().unwrap();
        load_until(stores, &recorded, &hot, until(expires))
            .await
            .unwrap();
    }
    let recorded = ledger
        .finalized_day(0, day("2026-12-22"))
        .await
        .unwrap()
        .unwrap();
    load_day(stores, &recorded, &hot).await.unwrap();
    let maintenance = hot.maintenance();

    // A snapshot that called the day expired, taken before another load extended it.
    let extended = maintenance
        .drop_expired_loan(day("2026-12-21"))
        .await
        .unwrap();
    let window_day = maintenance
        .drop_expired_loan(day("2026-12-22"))
        .await
        .unwrap();
    let expired = maintenance
        .drop_expired_loan(day("2026-12-20"))
        .await
        .unwrap();

    assert!(!extended && !window_day && expired);
    let after = kept(&world).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-21".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
}
