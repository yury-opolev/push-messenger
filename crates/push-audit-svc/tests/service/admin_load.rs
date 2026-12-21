//! The load action against PostgreSQL: the loan it makes, the cap it keeps and its access record.

use std::path::Path;

use chrono::{Duration, Utc};
use push_audit::record::Timestamp;
use push_audit_svc::admin::{ActionError, AdminActions, LoadInput, Rehydrate, TrailAdmin};
use push_audit_svc::export::plan::DayRange;
use push_audit_svc::hot::Hot;

use crate::admin_pg::{access_rows, admin_actor, finalized_days, pg_access, trail_admin};
use crate::common::{Memory, day, memory};
use crate::hot_world::HotWorld;
use crate::world::World;

fn input() -> LoadInput {
    LoadInput {
        range: DayRange {
            from: day("2026-12-20"),
            to: day("2026-12-21"),
        },
        conversation: None,
        actor: None,
    }
}

/// The admin actions over `hot`, with a cap of `max_bytes` for loans.
pub async fn loading_admin(
    world: &World,
    memory: &Memory,
    hot: Hot,
    rehydrate: Option<u64>,
) -> TrailAdmin {
    let mut admin = trail_admin(world, memory, Path::new("/unused"), pg_access(world));
    admin.hot = hot;
    admin.rehydrate = rehydrate.map(|max_bytes| Rehydrate {
        max_bytes,
        ttl: Duration::days(14),
        window_days: -1,
    });
    admin
}

#[tokio::test]
async fn a_load_brings_the_days_back_as_a_loan_and_records_the_access() {
    let hot = HotWorld::new().await;
    a_load_brings_the_days_back_as_a_loan(hot.hot().await).await;
}

/// A load brings the days back as a loan and records the access.
pub async fn a_load_brings_the_days_back_as_a_loan(hot: Hot) {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let admin = loading_admin(&world, &memory, hot.clone(), Some(1 << 30)).await;

    let done = admin.load(&admin_actor(), input()).await.unwrap();

    assert_eq!(done.loaded.len(), 2);
    assert_eq!(done.loaded[0].records, 2);
    let mut lines = 0;
    for target in ["2026-12-20", "2026-12-21"] {
        lines += hot.reader().day_lines(day(target), 0).await.unwrap().len();
    }
    assert_eq!(lines, 2);
    let held = hot.maintenance().days().await.unwrap();
    let loans: Vec<_> = held.iter().filter_map(|day| day.rehydrated_until).collect();
    assert_eq!(loans.len(), 2);
    assert!(loans.iter().all(|until| *until > Timestamp(Utc::now())));
    let rows = access_rows(&world).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["actor"]["kind"], "admin");
    assert_eq!(rows[0]["payload"]["action"], "load");
    assert_eq!(rows[0]["payload"]["filter"]["from_day"], "2026-12-20");

    let again = admin.load(&admin_actor(), input()).await.unwrap();

    assert!(again.loaded.is_empty() && again.skipped.is_empty());
    assert_eq!(again.extended.len(), 2);
}

fn limits(ttl_days: i64, window_days: i64) -> Option<Rehydrate> {
    Some(Rehydrate {
        max_bytes: 1 << 30,
        ttl: Duration::days(ttl_days),
        window_days,
    })
}

async fn loan_ends(hot: &HotWorld) -> Vec<Timestamp> {
    let held = hot.hot().await.maintenance().days().await.unwrap();
    held.iter().filter_map(|day| day.rehydrated_until).collect()
}

#[tokio::test]
async fn a_load_extends_a_shorter_loan_and_never_shortens_a_longer_one() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let hot = HotWorld::new().await;
    let mut admin = loading_admin(&world, &memory, hot.hot().await, Some(1 << 30)).await;
    admin.rehydrate = limits(1, -1);
    admin.load(&admin_actor(), input()).await.unwrap();
    let short = loan_ends(&hot).await;
    admin.rehydrate = limits(14, -1);

    let longer = admin.load(&admin_actor(), input()).await.unwrap();
    let extended = loan_ends(&hot).await;
    admin.rehydrate = limits(2, -1);
    let shorter = admin.load(&admin_actor(), input()).await.unwrap();

    assert!(
        extended
            .iter()
            .zip(&short)
            .all(|(now, before)| now > before)
    );
    assert!(
        longer
            .extended
            .iter()
            .all(|day| extended.contains(&day.expires_at))
    );
    assert_eq!(loan_ends(&hot).await, extended);
    assert!(
        shorter
            .extended
            .iter()
            .all(|day| extended.contains(&day.expires_at))
    );
}

#[tokio::test]
async fn a_day_inside_the_keepers_window_is_loaded_for_good_not_as_a_loan() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let hot = HotWorld::new().await;
    let mut admin = loading_admin(&world, &memory, hot.hot().await, Some(0)).await;
    admin.rehydrate = Some(Rehydrate {
        max_bytes: 0,
        ttl: Duration::days(14),
        window_days: 100_000,
    });

    let done = admin.load(&admin_actor(), input()).await.unwrap();

    assert_eq!(done.loaded.len(), 2);
    assert!(done.loaded.iter().all(|day| day.expires_at.is_none()));
    assert!(loan_ends(&hot).await.is_empty());
    assert_eq!(hot.rows().await, 2);
}

#[tokio::test]
async fn a_load_over_the_cap_is_refused_before_anything_is_inserted_or_recorded() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let hot = HotWorld::new().await;
    let admin = loading_admin(&world, &memory, hot.hot().await, Some(0)).await;

    let refused = admin.load(&admin_actor(), input()).await;

    assert!(matches!(refused, Err(ActionError::LoadTooLarge(_))));
    assert_eq!(hot.rows().await, 0);
    assert!(
        hot.hot()
            .await
            .maintenance()
            .days()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(access_rows(&world).await.is_empty());
}

#[tokio::test]
async fn with_the_hot_store_off_a_load_is_refused_and_unrecorded() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let hot = HotWorld::new().await;
    let admin = loading_admin(&world, &memory, hot.hot().await, None).await;

    let refused = admin.load(&admin_actor(), input()).await;

    assert!(matches!(refused, Err(ActionError::HotOff)));
    assert!(access_rows(&world).await.is_empty());
}
