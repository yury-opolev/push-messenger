//! The sweep of a legal hold against a fake Azure container.

use std::sync::Arc;

use super::*;
use crate::retention::holds::HoldCounts;
use crate::sink::VersionedBucket;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

/// The book of holds and the progress of the sweep, kept in memory.
#[derive(Default)]
pub(crate) struct Memory {
    pub state: Option<(bool, Option<Day>)>,
    /// Each hold: its day, whether it is push-audit's own, and when it was refused.
    pub book: BTreeMap<VersionKey, (Day, bool, Option<u64>)>,
    clock: u64,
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

#[async_trait::async_trait]
impl HoldBook for Memory {
    async fn note(&mut self, key: &VersionKey, day: Day, own: bool) -> Result<(), sqlx::Error> {
        self.book.insert(key.clone(), (day, own, None));
        Ok(())
    }

    async fn on_day(&mut self, day: Day) -> Result<BTreeSet<VersionKey>, sqlx::Error> {
        let on_day = self.book.iter().filter(|(_, hold)| hold.0 == day);
        Ok(on_day.map(|(key, _)| key.clone()).collect())
    }

    async fn known(&mut self, own: bool, limit: u64) -> Result<Vec<VersionKey>, sqlx::Error> {
        let known = self.book.iter().filter(|(_, hold)| hold.1 == own);
        let mut known: Vec<_> = known.map(|(key, hold)| (hold.2, key.clone())).collect();
        known.sort();
        let limit = usize::try_from(limit).unwrap();
        Ok(known.into_iter().map(|(_, key)| key).take(limit).collect())
    }

    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        self.clock += 1;
        self.book.get_mut(key).unwrap().2 = Some(self.clock);
        Ok(())
    }

    async fn seen(&mut self, _: &VersionKey) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn gone(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        self.book.remove(key);
        Ok(())
    }

    async fn holds_within(&mut self, from: Day, to: Day) -> Result<bool, sqlx::Error> {
        Ok(self.book.values().any(|hold| (from..=to).contains(&hold.0)))
    }

    async fn counts(&mut self) -> Result<HoldCounts, sqlx::Error> {
        let count = |wanted: &dyn Fn(bool, bool) -> bool| {
            let found = self
                .book
                .values()
                .filter(|hold| wanted(hold.1, hold.2.is_some()));
            i64::try_from(found.count()).unwrap()
        };
        Ok(HoldCounts {
            own: count(&|own, _| own),
            refused: count(&|own, refused| own && refused),
            not_own: count(&|own, _| !own),
        })
    }
}

/// Holds an object by hand, as a person does for a legal case.
async fn by_hand(fake: &FakeVersionedBucket, name: &str) {
    let listed = fake.versions(name).await.unwrap();
    fake.set_hold(name, &listed[0].version, true).await.unwrap();
}

fn names(held: Vec<(String, String)>) -> Vec<String> {
    held.into_iter().map(|(name, _)| name).collect()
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
async fn turning_the_hold_off_clears_only_the_holds_that_push_audit_set() {
    let (store, fake) = archive().await;
    let case = "days/0/2026-12-19/part-0";
    by_hand(&fake, case).await;
    let mut book = Memory::default();
    let on = sweep(&mut book, &store, true, 1_000).await.unwrap();
    assert_eq!((on.versions, on.seen), (6, 7));
    let counts = book.counts().await.unwrap();
    assert_eq!((counts.own, counts.not_own), (6, 1));

    let off = sweep(&mut book, &store, false, 1_000).await.unwrap();
    let cleared = clear(&mut book, &store, 1_000).await.unwrap();

    assert_eq!((off.versions, off.complete), (0, true));
    assert_eq!((cleared.versions, cleared.refused), (6, 0));
    assert_eq!(names(fake.held_versions()), [case]);
    let counts = book.counts().await.unwrap();
    assert_eq!((counts.own, counts.not_own), (0, 1));
}

#[tokio::test]
async fn a_refused_clear_does_not_stop_the_others_and_is_tried_again() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    sweep(&mut book, &store, true, 1_000).await.unwrap();
    let first = "attachments/2026-12-20/0000-copy";
    fake.refuse_to_clear(&[first]);

    let cleared = clear(&mut book, &store, 1_000).await.unwrap();

    assert_eq!((cleared.versions, cleared.refused), (6, 1));
    assert!(cleared.why.unwrap().contains(first));
    assert_eq!(names(fake.held_versions()), [first]);
    let counts = book.counts().await.unwrap();
    assert_eq!((counts.own, counts.refused), (1, 1));

    fake.refuse_to_clear(&[]);
    let again = clear(&mut book, &store, 1_000).await.unwrap();
    assert_eq!((again.versions, again.refused), (1, 0));
    assert_eq!(book.counts().await.unwrap(), HoldCounts::default());
}

#[tokio::test]
async fn refused_ones_do_not_keep_the_others_waiting_behind_the_limit() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    sweep(&mut book, &store, true, 1_000).await.unwrap();
    let all = names(fake.held_versions());
    let refused: Vec<&str> = all.iter().take(2).map(String::as_str).collect();
    fake.refuse_to_clear(&refused);

    for _ in 0..4 {
        clear(&mut book, &store, 2).await.unwrap();
    }

    assert_eq!(names(fake.held_versions()), refused);
}

#[tokio::test]
async fn a_hold_that_a_person_took_back_is_forgotten() {
    let (store, fake) = archive().await;
    let case = "days/0/2026-12-19/part-0";
    by_hand(&fake, case).await;
    let mut book = Memory {
        state: Some((false, None)),
        ..Memory::default()
    };
    sweep(&mut book, &store, false, 1_000).await.unwrap();
    recheck(&mut book, &store, 10).await.unwrap();
    assert_eq!(book.counts().await.unwrap().not_own, 1);

    let version = fake.held_versions()[0].1.clone();
    fake.set_hold(case, &version, false).await.unwrap();
    recheck(&mut book, &store, 10).await.unwrap();

    assert_eq!(book.counts().await.unwrap().not_own, 0);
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
    for (held, versions) in [(true, 7), (false, 0), (true, 7)] {
        let swept = sweep(&mut progress, &archive.0, held, 1_000).await.unwrap();
        assert_eq!((swept.versions, swept.complete), (versions, true));
        three_idle_passes(&mut progress, &archive, held).await;
        if !held {
            clear(&mut progress, &archive.0, 1_000).await.unwrap();
        }
    }
    assert_eq!(archive.1.held_versions().len(), 7);
}

#[tokio::test]
async fn a_state_that_an_earlier_version_left_is_read_once_and_clears_nothing() {
    let archive = archive().await;
    let mut progress = Memory {
        state: Some((false, None)),
        ..Memory::default()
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
async fn the_holds_of_an_earlier_version_are_left_for_an_operator() {
    let (store, fake) = archive().await;
    let held = store.clone().holding(true);
    let name = "days/0/2026-12-19/part-1";
    held.create(name, b"held".to_vec()).await.unwrap();
    let before = fake.hold_changes();
    // The hold was on, and nobody wrote down who set what.
    let mut book = Memory {
        state: Some((true, Some(ALL_DAYS))),
        ..Memory::default()
    };

    let swept = sweep(&mut book, &store, false, 1_000).await.unwrap();
    clear(&mut book, &store, 1_000).await.unwrap();

    assert_eq!((swept.seen, swept.versions), (8, 0));
    assert_eq!(fake.hold_changes(), before);
    assert_eq!(names(fake.held_versions()), [name]);
    assert_eq!(book.counts().await.unwrap().not_own, 1);
}

#[derive(Debug, Default)]
struct Log(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl crate::sink::HoldLog for Log {
    async fn held(&self, name: &str, _: &str) {
        self.0.lock().unwrap().push(name.into());
    }
}

#[tokio::test]
async fn a_hold_on_a_new_object_is_written_down() {
    let (store, _) = FakeVersionedBucket::store(Settings::azure());
    let log = Arc::new(Log::default());
    let store = store.logging_holds(log.clone());
    store
        .create("days/0/2026-12-18/a", b"a".to_vec())
        .await
        .unwrap();
    let held = store.holding(true);
    held.create("days/0/2026-12-18/b", b"b".to_vec())
        .await
        .unwrap();
    assert_eq!(*log.0.lock().unwrap(), ["days/0/2026-12-18/b"]);
}

#[tokio::test]
async fn a_long_look_for_holds_stops_at_the_limit_and_goes_on() {
    let (store, _) = archive().await;
    let mut progress = Memory {
        state: Some((false, None)),
        ..Memory::default()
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
        ..Memory::default()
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
