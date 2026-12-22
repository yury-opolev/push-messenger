//! The keeper's prune against PostgreSQL and a real chain of finalized days.

use std::time::Duration;

use push_audit::record::{Day, Timestamp};
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::hot::Hot;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::load::{load_day, load_until};

use crate::common::day;
use crate::hot_fixture::{Fixture, finalized_days};
use crate::hot_world::HotWorld;

const TODAY: &str = "2026-12-23";

async fn kept(hot: &Hot) -> Vec<String> {
    let days = hot.maintenance().days().await.unwrap();
    days.iter().map(|hot| hot.day.to_string()).collect()
}

async fn tick(hot: &Hot, fixture: &Fixture, limits: Limits) -> Keeper {
    let keeper = Keeper::new(hot.clone(), limits, Duration::ZERO, 0);
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    keeper.tick(&mut ledger, stores, day(TODAY)).await.unwrap();
    keeper
}

/// Loads `day` as a keeper that looked back far enough would have.
async fn load(hot: &Hot, fixture: &Fixture, target: Day) {
    let mut ledger = fixture.memory.ledger.clone();
    let recorded = ledger.finalized_day(0, target).await.unwrap().unwrap();
    load_day(&fixture.memory.stores, &recorded, hot)
        .await
        .unwrap();
}

/// How many lines the hot store holds for the three finalized days.
async fn lines_held(hot: &Hot) -> usize {
    let reader = hot.reader();
    let mut count = 0;
    for target in ["2026-12-20", "2026-12-21", "2026-12-22"] {
        count += reader.day_lines(day(target), 0).await.unwrap().len();
    }
    count
}

#[tokio::test]
async fn a_day_past_its_time_stays_until_it_is_loaded_from_its_manifest_and_then_goes() {
    let world = HotWorld::new().await;
    stays_until_loaded_then_goes(world.hot().await).await;
}

/// A day past its time stays until it is loaded from its manifest, then goes.
pub async fn stays_until_loaded_then_goes(hot: Hot) {
    let fixture = finalized_days().await;
    hot.maintenance()
        .ensure_days(day("2026-12-20"), day("2026-12-20"))
        .await
        .unwrap();
    let limits = Limits {
        days: 1,
        max_bytes: None,
    };

    tick(&hot, &fixture, limits).await;
    let before = kept(&hot).await;
    load(&hot, &fixture, day("2026-12-20")).await;
    tick(&hot, &fixture, limits).await;

    assert!(before.contains(&"2026-12-20".to_string()), "{before:?}");
    let after = kept(&hot).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
    assert_eq!(lines_held(&hot).await, fixture.counts[2]);
}

#[tokio::test]
async fn the_size_limit_drops_exactly_the_oldest_loaded_day() {
    let world = HotWorld::new().await;
    size_limit_drops_the_oldest(world.hot().await).await;
}

/// The size limit drops exactly the oldest loaded day.
pub async fn size_limit_drops_the_oldest(hot: Hot) {
    let fixture = finalized_days().await;
    let loose = Limits {
        days: 5,
        max_bytes: None,
    };
    let keeper = tick(&hot, &fixture, loose).await;
    let days = keeper.hot().maintenance().days().await.unwrap();
    let total: u64 = days.iter().map(|hot| hot.bytes).sum();
    let tight = Limits {
        max_bytes: Some(total - days[0].bytes),
        ..loose
    };

    tick(&hot, &fixture, tight).await;

    let after = kept(&hot).await;
    assert_eq!(after.first().map(String::as_str), Some("2026-12-21"));
    assert_eq!(after.len(), days.len() - 1);
}

#[tokio::test]
async fn a_loan_stays_until_its_time_is_over_and_the_window_goes_on_around_it() {
    let world = HotWorld::new().await;
    a_loan_stays_until_over(world.hot().await).await;
}

/// Loans past the window stay until their time is over.
pub async fn a_loan_stays_until_over(hot: Hot) {
    let fixture = finalized_days().await;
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

    tick(&hot, &fixture, limits).await;

    let after = kept(&hot).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-21".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
}

#[tokio::test]
async fn an_expired_loan_is_dropped_only_if_it_is_still_expired_when_the_drop_runs() {
    let world = HotWorld::new().await;
    an_expired_loan_is_dropped_only_if_still_expired(world.hot().await).await;
}

/// An expired loan is dropped only while it is still expired when the drop runs.
pub async fn an_expired_loan_is_dropped_only_if_still_expired(hot: Hot) {
    let fixture = finalized_days().await;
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
    let after = kept(&hot).await;
    assert!(!after.contains(&"2026-12-20".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-21".to_string()), "{after:?}");
    assert!(after.contains(&"2026-12-22".to_string()), "{after:?}");
}
