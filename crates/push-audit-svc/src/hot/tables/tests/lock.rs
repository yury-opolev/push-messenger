//! The lock of a day, resets, markers, loans and dropping days.

use std::time::Duration;

use chrono::Utc;
use push_audit::record::Timestamp;

use super::*;
use crate::hot::tables::layout::{DAYS_PARTITION, Month, day_table, month_tables};
use crate::hot::tables::state::{LEASE_UNTIL, change, stamp};
use crate::hot::tables::store::{ANY, Operation, TableStore};
use crate::hot::{HotError, HotMaintenance, HotReader, HotWriter};

/// Makes the lease of a day run out.
async fn expire_lease(tables: &MemoryTables, target: &str) {
    let past = stamp(Utc::now() - chrono::Duration::seconds(5));
    let entity = change(day(target)).with(LEASE_UNTIL, past);
    let steps = [Operation::merge(entity, ANY)];
    tables
        .transact(day_table(), DAYS_PARTITION, &steps)
        .await
        .unwrap();
}

fn one_line(target: &str) -> Vec<HotLine> {
    vec![Chain::new(target).push(1, Some(101), None)]
}

#[tokio::test]
async fn a_second_taker_gets_none_and_dropping_the_lock_frees_the_day() {
    let (_, hot) = rig();
    let target = day("2026-12-20");

    let first = hot.try_lock_day(target).await.unwrap();
    let second = hot.try_lock_day(target).await.unwrap();
    drop(first);
    let mut third = None;
    for _ in 0..100 {
        third = hot.try_lock_day(target).await.unwrap();
        if third.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(second.is_none());
    assert!(third.is_some());
}

#[tokio::test]
async fn a_lease_that_ran_out_is_taken_over() {
    let (tables, hot) = rig();
    let other = hot_on(&tables);
    let target = day("2026-12-20");
    let _first = hot.try_lock_day(target).await.unwrap().unwrap();
    assert!(other.try_lock_day(target).await.unwrap().is_none());

    expire_lease(&tables, "2026-12-20").await;

    assert!(other.try_lock_day(target).await.unwrap().is_some());
}

#[tokio::test]
async fn a_reset_and_a_marker_need_the_lock() {
    let (_, hot) = rig();
    let target = day("2026-12-20");
    hot.ensure_days(target, target).await.unwrap();

    let reset = hot.reset_day(target).await;
    let marked = hot.mark_loaded(&loaded(target, 0)).await;

    assert!(matches!(reset, Err(HotError::NotLocked(held)) if held == target));
    assert!(matches!(marked, Err(HotError::NotLocked(_))));
}

#[tokio::test]
async fn a_holder_that_lost_its_lease_cannot_reset_or_mark() {
    let (tables, hot) = rig();
    let usurper = hot_on(&tables);
    let target = day("2026-12-20");
    let _stale = hot.try_lock_day(target).await.unwrap().unwrap();
    expire_lease(&tables, "2026-12-20").await;
    let _fresh = usurper.try_lock_day(target).await.unwrap().unwrap();

    let reset = hot.reset_day(target).await;
    let marked = hot.mark_loaded(&loaded(target, 0)).await;
    let marker_free = usurper.reset_day(target).await;

    assert!(matches!(reset, Err(HotError::NotLocked(_))));
    assert!(matches!(marked, Err(HotError::NotLocked(_))));
    marker_free.unwrap();
    assert!(hot.loaded_days(target, target).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_day_that_is_marked_reports_its_manifest_size_and_records() {
    let (_, hot) = rig();
    let lines = one_line("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &lines).await;
    let target = day("2026-12-20");

    let days = hot.days().await.unwrap();
    let marked = hot.loaded_days(target, target).await.unwrap();

    assert_eq!(days.len(), 1);
    assert_eq!(days[0].manifest, Some(Hash([4; 32])));
    assert_eq!(days[0].bytes, lines[0].text.len() as u64);
    assert_eq!(marked.len(), 1);
    assert_eq!((marked[0].records, marked[0].shard), (1, 0));
    assert_eq!(
        hot.family_sizes().await.unwrap().total_bytes(),
        days[0].bytes
    );
}

#[tokio::test]
async fn a_reset_empties_the_day_and_its_marker_and_hides_the_old_generation() {
    let (tables, hot) = rig();
    let lines = one_line("2026-12-20");
    let target = day("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &lines).await;

    hot.reset_day(target).await.unwrap();

    assert!(hot.day_lines(target, 0).await.unwrap().is_empty());
    assert!(hot.loaded_days(target, target).await.unwrap().is_empty());
    let [conversations, _] = month_tables(Month::of(target));
    let old = tables
        .query(&conversations, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        old.len(),
        1,
        "the old generation stays until its month goes"
    );
    hot.insert(&lines).await.unwrap();
    assert_eq!(
        hot.day_lines(target, 0).await.unwrap(),
        [lines[0].text.clone()]
    );
}

#[tokio::test]
async fn a_day_is_dropped_only_with_a_marker() {
    let (tables, hot) = rig();
    let today = day_of_this_month();
    let target = day(&today);
    hot.ensure_days(target, target).await.unwrap();
    hot.insert(&one_line(&today)).await.unwrap();

    let refused = hot.drop_day(target).await;
    let lock = hot.try_lock_day(target).await.unwrap().unwrap();
    hot.mark_loaded(&loaded(target, 1)).await.unwrap();
    hot.drop_day(target).await.unwrap();
    drop(lock);

    assert!(matches!(refused, Err(HotError::Refused(_))));
    assert!(hot.days().await.unwrap().is_empty());
    let left = tables
        .query(day_table(), &Default::default())
        .await
        .unwrap();
    let rows: Vec<&str> = left.iter().map(|entity| entity.row.as_str()).collect();
    let tombstone = format!("{}~", today.replace('-', ""));
    assert_eq!(rows, [tombstone.as_str()], "only the tombstone is left");
}

#[tokio::test]
async fn a_loan_only_grows_and_a_day_that_is_not_a_loan_has_none() {
    let (_, hot) = rig();
    let target = day("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &one_line("2026-12-20")).await;
    let soon = Timestamp(Utc::now() + chrono::Duration::hours(1));
    let later = Timestamp(Utc::now() + chrono::Duration::hours(2));
    assert_eq!(hot.extend_loan(target, soon).await.unwrap(), None);
    hot.reset_day(target).await.unwrap();
    let mut mark = loaded(target, 0);
    mark.rehydrated_until = Some(soon);
    hot.mark_loaded(&mark).await.unwrap();

    let grown = hot.extend_loan(target, later).await.unwrap();
    let kept = hot.extend_loan(target, soon).await.unwrap();

    assert_eq!(grown.map(|end| stamp(end.0)), Some(stamp(later.0)));
    assert_eq!(kept.map(|end| stamp(end.0)), Some(stamp(later.0)));
    assert_eq!(
        hot.extend_loan(day("2026-01-01"), later).await.unwrap(),
        None
    );
    let days = hot.days().await.unwrap();
    assert_eq!(
        days[0].rehydrated_until.map(|end| stamp(end.0)),
        Some(stamp(later.0))
    );
}

#[tokio::test]
async fn an_expired_loan_is_dropped_and_an_extended_one_stays() {
    let (_, hot) = rig();
    let target = day("2026-12-20");
    let lock = load(&hot, "2026-12-20", &one_line("2026-12-20")).await;
    hot.reset_day(target).await.unwrap();
    let mut mark = loaded(target, 0);
    mark.rehydrated_until = Some(Timestamp(Utc::now() - chrono::Duration::seconds(1)));
    hot.mark_loaded(&mark).await.unwrap();
    drop(lock);
    let later = Timestamp(Utc::now() + chrono::Duration::hours(1));

    hot.extend_loan(target, later).await.unwrap();
    let extended = hot.drop_expired_loan(target).await.unwrap();
    let missing = hot.drop_expired_loan(day("2026-01-01")).await.unwrap();

    assert!(!extended && !missing);
    assert_eq!(hot.days().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_loan_that_is_over_goes_with_its_day() {
    let (_, hot) = rig();
    let target = day("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &one_line("2026-12-20")).await;
    hot.reset_day(target).await.unwrap();
    let mut mark = loaded(target, 0);
    mark.rehydrated_until = Some(Timestamp(Utc::now() - chrono::Duration::seconds(1)));
    hot.mark_loaded(&mark).await.unwrap();

    let dropped = hot.drop_expired_loan(target).await.unwrap();

    assert!(dropped);
    assert!(hot.days().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_month_table_goes_only_when_its_month_is_past_and_empty_of_days() {
    let (tables, hot) = rig();
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let _now = load(&hot, &today, &one_line(&today)).await;
    let _a = load(&hot, "2025-01-10", &one_line("2025-01-10")).await;
    let _b = load(&hot, "2025-01-11", &one_line("2025-01-11")).await;
    let names = || async { tables.list_tables("pushaudit").await.unwrap() };
    assert_eq!(names().await.len(), 5);

    hot.drop_day(day("2025-01-10")).await.unwrap();
    let with_one_day_left = names().await;
    hot.drop_day(day("2025-01-11")).await.unwrap();
    let after = names().await;

    assert_eq!(with_one_day_left.len(), 5);
    assert_eq!(after.len(), 3);
    let left = tables
        .query(day_table(), &Default::default())
        .await
        .unwrap();
    assert_eq!(
        left.len(),
        2,
        "only today's entity and marker are left: {left:?}"
    );
    assert!(
        after.iter().all(|name| !name.ends_with("202501")),
        "{after:?}"
    );
}

#[tokio::test]
async fn a_held_lease_is_renewed_and_a_lost_one_stops_the_renewals() {
    let tables = Arc::new(MemoryTables::new());
    let hot = renewing_every(&tables, Duration::from_millis(10));
    let usurper = hot_on(&tables);
    let target = day("2026-12-20");
    let lease_end = || async {
        hot.day_row(target)
            .await
            .unwrap()
            .unwrap()
            .lease_until
            .unwrap()
    };

    let _lock = hot.try_lock_day(target).await.unwrap().unwrap();
    let first = lease_end().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let renewed = lease_end().await;
    expire_lease(&tables, "2026-12-20").await;
    let _taken = usurper.try_lock_day(target).await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(renewed > first);
    let row = hot.day_row(target).await.unwrap().unwrap();
    assert!(row.leased(Utc::now()), "the new holder keeps the lease");
}

#[tokio::test]
async fn a_change_to_the_day_by_someone_else_does_not_cost_the_holder_its_lease() {
    let (_, hot) = rig();
    let target = day("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &one_line("2026-12-20")).await;
    hot.reset_day(target).await.unwrap();
    let mut mark = loaded(target, 0);
    mark.rehydrated_until = Some(Timestamp(Utc::now() + chrono::Duration::hours(1)));
    hot.mark_loaded(&mark).await.unwrap();
    let later = Timestamp(Utc::now() + chrono::Duration::hours(2));

    hot.extend_loan(target, later).await.unwrap();

    hot.reset_day(target).await.unwrap();
    hot.mark_loaded(&loaded(target, 0)).await.unwrap();
}
