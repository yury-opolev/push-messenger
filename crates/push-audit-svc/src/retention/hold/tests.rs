//! The sweep of a legal hold against a fake Azure container.

use std::sync::Arc;

use super::*;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

/// The progress of a sweep, kept in memory.
#[derive(Default)]
struct Memory {
    state: Option<(bool, Option<Day>)>,
}

#[async_trait::async_trait]
impl HoldProgress for Memory {
    async fn state(&mut self) -> Result<Option<(bool, Option<Day>)>, sqlx::Error> {
        Ok(self.state)
    }

    async fn start(&mut self, held: bool) -> Result<(), sqlx::Error> {
        self.state = Some((held, None));
        Ok(())
    }

    async fn done(&mut self, day: Day) -> Result<(), sqlx::Error> {
        if let Some((_, through)) = &mut self.state {
            *through = Some(day);
        }
        Ok(())
    }
}

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

/// An archive with objects of three days and a probe, in a fake Azure container.
async fn archive() -> (TrailStore, Arc<FakeVersionedBucket>) {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    for name in [
        "days/0/2026-12-18/part-0",
        "days/0/2026-12-18/part-1",
        "manifests/0/2026-12-18.json",
        "days/0/2026-12-19/part-0",
        "manifests/0/2026-12-19.json",
        "committed/0/2026-12-20.json",
        "attachments/2026-12-20/0000-copy",
        "lock-probe/probe-1",
    ] {
        store.create(name, name.as_bytes().to_vec()).await.unwrap();
    }
    (store, fake)
}

#[test]
fn an_object_belongs_to_the_day_in_its_name() {
    assert_eq!(day_of("days/0/2026-12-18/part-0"), Some(day("2026-12-18")));
    assert_eq!(
        day_of("manifests/0/2026-12-18.json"),
        Some(day("2026-12-18"))
    );
    assert_eq!(
        day_of("attachments/2026-12-18/0000-copy"),
        Some(day("2026-12-18"))
    );
    assert_eq!(day_of("lock-probe/probe-1"), None);
    assert_eq!(day_of("days/0"), None);
}

#[tokio::test]
async fn a_sweep_holds_every_version_of_every_day_and_leaves_the_probe() {
    let (store, fake) = archive().await;
    let mut progress = Memory::default();

    let swept = sweep(&mut progress, &store, true, 1_000).await.unwrap();

    assert_eq!(swept.versions, 7);
    assert!(swept.complete);
    assert_eq!(swept.through, Some(day("2026-12-20")));
    let held = fake.held_versions();
    assert_eq!(held.len(), 7);
    assert!(held.iter().all(|(name, _)| !name.starts_with("lock-probe")));
    assert_eq!(progress.state, Some((true, Some(ALL_DAYS))));
}

#[tokio::test]
async fn a_sweep_that_stops_goes_on_from_the_last_day_it_finished() {
    let (store, fake) = archive().await;
    let mut progress = Memory::default();

    let first = sweep(&mut progress, &store, true, 1).await.unwrap();
    let after_first = fake.held_versions().len();
    let second = sweep(&mut progress, &store, true, 1).await.unwrap();
    let rest = sweep(&mut progress, &store, true, 1_000).await.unwrap();

    assert_eq!((first.versions, first.complete), (3, false));
    assert_eq!(first.through, Some(day("2026-12-18")));
    assert_eq!(after_first, 3);
    assert_eq!(
        (second.versions, second.through),
        (2, Some(day("2026-12-19")))
    );
    assert_eq!((rest.versions, rest.complete), (2, true));
    assert_eq!(fake.held_versions().len(), 7);
}

#[tokio::test]
async fn turning_the_hold_off_clears_every_hold_and_never_held_archives_are_not_touched() {
    let (store, fake) = archive().await;
    let mut progress = Memory::default();
    sweep(&mut progress, &store, true, 1_000).await.unwrap();

    let cleared = sweep(&mut progress, &store, false, 1_000).await.unwrap();
    let mut never = Memory::default();
    let untouched = sweep(&mut never, &store, false, 1_000).await.unwrap();

    assert_eq!(cleared.versions, 7);
    assert!(fake.held_versions().is_empty());
    assert_eq!(
        untouched,
        Swept {
            complete: true,
            ..Swept::default()
        }
    );
}

/// Runs three passes and checks that none asks the archive for anything.
async fn three_idle_passes(
    progress: &mut Memory,
    (store, fake): &(TrailStore, Arc<FakeVersionedBucket>),
    held: bool,
) {
    let before = fake.lists();
    for _ in 0..3 {
        let swept = sweep(progress, store, held, 1_000).await.unwrap();
        assert_eq!((swept.versions, swept.complete), (0, true));
    }
    assert_eq!(fake.lists(), before);
}

#[tokio::test]
async fn passes_with_no_hold_ever_set_do_not_ask_the_archive() {
    let mut progress = Memory::default();
    three_idle_passes(&mut progress, &archive().await, false).await;
    assert_eq!(progress.state, None);
}

#[tokio::test]
async fn a_finished_sweep_does_not_start_over() {
    let archive = archive().await;
    let mut progress = Memory::default();
    for held in [true, false, true] {
        let swept = sweep(&mut progress, &archive.0, held, 1_000).await.unwrap();
        assert_eq!((swept.versions, swept.complete), (7, true));
        three_idle_passes(&mut progress, &archive, held).await;
    }
    assert_eq!(archive.1.held_versions().len(), 7);
}

#[tokio::test]
async fn a_state_that_an_earlier_version_left_is_read_once_and_clears_nothing() {
    let archive = archive().await;
    let mut progress = Memory {
        state: Some((false, None)),
    };
    let swept = sweep(&mut progress, &archive.0, false, 1_000)
        .await
        .unwrap();
    assert_eq!((swept.seen, swept.versions), (7, 0));
    assert!(swept.complete);
    assert_eq!(archive.1.hold_changes(), 0);
    three_idle_passes(&mut progress, &archive, false).await;
}

#[tokio::test]
async fn only_a_version_that_is_held_is_cleared() {
    let (store, fake) = archive().await;
    let held = store.clone().holding(true);
    let name = "days/0/2026-12-19/part-1";
    held.create(name, b"held".to_vec()).await.unwrap();
    let before = fake.hold_changes();
    let mut progress = Memory {
        state: Some((false, None)),
    };

    let swept = sweep(&mut progress, &store, false, 1_000).await.unwrap();

    assert_eq!((swept.seen, swept.versions), (8, 1));
    assert_eq!(fake.hold_changes() - before, 1);
    assert!(fake.held_versions().is_empty());
}

#[tokio::test]
async fn a_long_look_for_holds_stops_at_the_limit_and_goes_on() {
    let (store, _) = archive().await;
    let mut progress = Memory {
        state: Some((false, None)),
    };

    let first = sweep(&mut progress, &store, false, 1).await.unwrap();
    let rest = sweep(&mut progress, &store, false, 1_000).await.unwrap();

    assert_eq!((first.seen, first.complete), (3, false));
    assert_eq!((rest.seen, rest.complete), (4, true));
}

#[tokio::test]
async fn an_archive_without_legal_holds_refuses_a_hold_and_has_nothing_to_clear() {
    let (store, _) = FakeVersionedBucket::store(Settings::default());

    let wanted = sweep(&mut Memory::default(), &store, true, 10).await;
    let mut was_held = Memory {
        state: Some((true, None)),
    };
    let cleared = sweep(&mut was_held, &store, false, 10).await.unwrap();

    assert!(matches!(wanted, Err(RetentionError::NoHolder)));
    assert!(cleared.complete);
}

#[tokio::test]
async fn an_object_written_while_the_hold_is_on_is_held_at_once() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    let held = store.clone().holding(true);
    let not_held = store.clone().holding(false);

    not_held
        .create("days/0/2026-12-18/c", b"c".to_vec())
        .await
        .unwrap();
    store
        .create("days/0/2026-12-18/a", b"a".to_vec())
        .await
        .unwrap();
    held.create("days/0/2026-12-18/b", b"b".to_vec())
        .await
        .unwrap();

    let names: Vec<String> = fake
        .held_versions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["days/0/2026-12-18/b"]);
}
