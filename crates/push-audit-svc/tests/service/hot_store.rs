//! The hot store's writer, maintenance and `none` backend.

use push_audit::record::Day;
use push_audit::{ChainWriter, Hash, Segment};
use push_audit_svc::hot::{Hot, HotError, HotLine, LoadedDay, Query};

use crate::common::{at, day, record};
use crate::hot_world::HotWorld;

/// Lines of `day_text`'s chain for the subjects `1..=count`.
pub fn day_lines(day_text: &str, count: u128) -> Vec<HotLine> {
    let segment = Segment {
        day: day(day_text),
        shard: 0,
    };
    let mut writer = ChainWriter::new(segment, Hash::ZERO);
    let now = at(&format!("{day_text}T10:00:00Z"));
    (1..=count)
        .map(|subject| {
            let line = writer.append(record(subject), now).unwrap();
            HotLine::try_from(&line).unwrap()
        })
        .collect()
}

fn loaded(day: Day, records: u64) -> LoadedDay {
    LoadedDay {
        day,
        shard: 0,
        manifest: Hash([4; 32]),
        records,
        rehydrated_until: None,
    }
}

#[tokio::test]
async fn inserting_a_line_twice_stores_it_once() {
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    let today = day("2026-12-20");
    hot.maintenance().ensure_days(today, today).await.unwrap();
    let lines = day_lines("2026-12-20", 3);

    hot.writer().insert(&lines).await.unwrap();
    hot.writer().insert(&lines).await.unwrap();

    assert_eq!(world.rows().await, 3);
    let stored: Vec<String> = sqlx::query_scalar("SELECT line FROM audit.record ORDER BY seq")
        .fetch_all(&world.owner)
        .await
        .unwrap();
    let written: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(stored, written);
}

#[tokio::test]
async fn days_report_their_size_and_the_manifest_they_were_loaded_from() {
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    let (first, last) = (day("2026-12-20"), day("2026-12-21"));
    hot.maintenance().ensure_days(first, last).await.unwrap();
    hot.writer()
        .insert(&day_lines("2026-12-20", 2))
        .await
        .unwrap();
    hot.writer().mark_loaded(&loaded(first, 2)).await.unwrap();
    hot.writer().mark_loaded(&loaded(first, 2)).await.unwrap();

    let days = hot.maintenance().days().await.unwrap();

    assert_eq!(days.len(), 2);
    assert_eq!(
        (days[0].day, days[0].manifest),
        (first, Some(Hash([4; 32])))
    );
    assert!(days[0].bytes > 0);
    assert_eq!((days[1].day, days[1].manifest), (last, None));
}

#[tokio::test]
async fn a_day_with_a_marker_is_dropped_with_its_partition_and_marker() {
    let world = HotWorld::new().await;
    let hot = world.hot().await;
    let target = day("2026-12-20");
    hot.maintenance().ensure_days(target, target).await.unwrap();
    hot.writer()
        .insert(&day_lines("2026-12-20", 2))
        .await
        .unwrap();

    let refused = hot.maintenance().drop_day(target).await;
    hot.writer().mark_loaded(&loaded(target, 2)).await.unwrap();
    hot.maintenance().drop_day(target).await.unwrap();

    assert!(matches!(refused, Err(HotError::Database(_))));
    assert!(hot.maintenance().days().await.unwrap().is_empty());
    let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.loaded_day")
        .fetch_one(&world.owner)
        .await
        .unwrap();
    assert_eq!(markers, 0);
}

#[tokio::test]
async fn the_none_hot_store_accepts_writes_holds_nothing_and_cannot_be_read() {
    let hot = Hot::none();
    let today = day("2026-12-20");
    let query = Query {
        from: today,
        to: today,
        conversation: None,
        actor: None,
    };

    hot.maintenance().ensure_days(today, today).await.unwrap();
    hot.writer()
        .insert(&day_lines("2026-12-20", 1))
        .await
        .unwrap();
    hot.writer().mark_loaded(&loaded(today, 1)).await.unwrap();
    hot.maintenance().drop_day(today).await.unwrap();

    assert!(hot.maintenance().days().await.unwrap().is_empty());
    let read = hot.reader().candidates(&query).await;
    assert!(matches!(read, Err(HotError::Disabled)));
}
