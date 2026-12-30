//! The legal hold of an archive against a fake Azure container.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;
use crate::retention::holds::HoldCounts;
use crate::sink::VersionedBucket;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

/// The book of holds, kept in memory.
#[derive(Default)]
pub(crate) struct Memory {
    pub book: BTreeMap<VersionKey, Noted>,
}

impl Memory {
    fn put(&mut self, key: &VersionKey, own: bool) {
        let noted = Noted {
            key: key.clone(),
            own,
            clearing: false,
            refused_at: None,
        };
        self.book.insert(key.clone(), noted);
    }

    async fn numbers(&mut self) -> (i64, i64, i64) {
        let counts = self.counts().await.unwrap();
        (counts.own, counts.refused, counts.not_own)
    }
}

#[async_trait::async_trait]
impl HoldBook for Memory {
    async fn all(&mut self) -> Result<Vec<Noted>, sqlx::Error> {
        Ok(self.book.values().cloned().collect())
    }

    async fn note_own(&mut self, key: &VersionKey, _: Day) -> Result<(), sqlx::Error> {
        self.put(key, true);
        Ok(())
    }

    async fn note_others(&mut self, held: &[(VersionKey, Day)]) -> Result<(), sqlx::Error> {
        for (key, _) in held {
            if self.book.get(key).is_none_or(|noted| noted.clearing) {
                self.put(key, false);
            }
        }
        Ok(())
    }

    async fn clearing(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        self.book.get_mut(key).unwrap().clearing = true;
        Ok(())
    }

    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        let noted = self.book.get_mut(key).unwrap();
        noted.clearing = false;
        noted.refused_at = Some(chrono::Utc::now());
        Ok(())
    }

    async fn kept(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        self.book.get_mut(key).unwrap().clearing = false;
        Ok(())
    }

    async fn forget_refusals(&mut self) -> Result<(), sqlx::Error> {
        self.book
            .values_mut()
            .for_each(|noted| noted.refused_at = None);
        Ok(())
    }

    async fn gone(&mut self, keys: &[VersionKey]) -> Result<(), sqlx::Error> {
        self.book.retain(|key, _| !keys.contains(key));
        Ok(())
    }

    async fn counts(&mut self) -> Result<HoldCounts, sqlx::Error> {
        let count = |wanted: fn(&Noted) -> bool| {
            i64::try_from(self.book.values().filter(|noted| wanted(noted)).count()).unwrap()
        };
        Ok(HoldCounts {
            own: count(|noted| noted.own),
            refused: count(|noted| noted.own && noted.refused_at.is_some()),
            not_own: count(|noted| !noted.own),
        })
    }
}

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

/// The object that a person holds.
const CASE: &str = "days/0/2026-12-19/part-0";

/// An archive with seven objects of three days and a probe, in a fake Azure container.
async fn archive() -> (TrailStore, Arc<FakeVersionedBucket>) {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    for name in [
        "days/0/2026-12-18/part-0",
        "days/0/2026-12-18/part-1",
        "manifests/0/2026-12-18.json",
        CASE,
        "manifests/0/2026-12-19.json",
        "committed/0/2026-12-20.json",
        "attachments/2026-12-20/0000-copy",
        "lock-probe/probe-1",
    ] {
        store.create(name, name.as_bytes().to_vec()).await.unwrap();
    }
    (store, fake)
}

async fn key(fake: &FakeVersionedBucket, name: &str) -> VersionKey {
    let versions = fake.versions(name).await.unwrap();
    (name.into(), versions[0].version.clone())
}

/// Holds an object, or releases it, as a person does for a legal case.
async fn by_hand(fake: &FakeVersionedBucket, name: &str, held: bool) {
    let (name, version) = key(fake, name).await;
    fake.set_hold(&name, &version, held).await.unwrap();
}

fn held(fake: &FakeVersionedBucket) -> Vec<String> {
    fake.held_versions()
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

async fn pass(book: &mut Memory, store: &TrailStore, wanted: bool) -> Swept {
    sweep(book, store, wanted, 1_000).await.unwrap()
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
async fn a_pass_holds_every_version_of_every_day_and_leaves_the_probe() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();

    assert_eq!(pass(&mut book, &store, true).await.set, 7);

    assert_eq!(held(&fake).len(), 7);
    assert!(
        held(&fake)
            .iter()
            .all(|name| !name.starts_with("lock-probe"))
    );
    assert_eq!(book.numbers().await, (7, 0, 0));
    assert_eq!(pass(&mut book, &store, true).await, Swept::default());
}

#[tokio::test]
async fn a_pass_stops_at_its_limit_and_the_next_one_goes_on() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    for (wanted, left) in [(true, [3, 6, 7]), (false, [4, 1, 0])] {
        for left in left {
            sweep(&mut book, &store, wanted, 3).await.unwrap();
            assert_eq!(held(&fake).len(), left);
        }
    }
}

#[tokio::test]
async fn turning_the_hold_off_clears_only_the_holds_that_push_audit_set() {
    let (store, fake) = archive().await;
    by_hand(&fake, CASE, true).await;
    let mut book = Memory::default();
    assert_eq!(pass(&mut book, &store, true).await.set, 6);
    assert_eq!(book.numbers().await, (6, 0, 1));

    let off = pass(&mut book, &store, false).await;

    assert_eq!((off.cleared, off.refused), (6, 0));
    assert_eq!(held(&fake), [CASE]);
    assert_eq!(book.numbers().await, (0, 0, 1));
}

#[tokio::test]
async fn a_hold_that_a_person_sets_or_takes_back_is_seen_in_the_next_pass() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, false).await;
    assert_eq!(book.numbers().await, (0, 0, 0));
    by_hand(&fake, CASE, true).await;
    pass(&mut book, &store, false).await;
    assert_eq!(book.numbers().await, (0, 0, 1));

    by_hand(&fake, CASE, false).await;
    pass(&mut book, &store, false).await;
    assert_eq!(book.numbers().await, (0, 0, 0));
}

#[tokio::test]
async fn an_object_is_held_again_when_a_person_takes_back_a_hold_that_is_wanted() {
    let (store, fake) = archive().await;
    by_hand(&fake, CASE, true).await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    by_hand(&fake, CASE, false).await;

    assert_eq!(pass(&mut book, &store, true).await.set, 1);

    assert_eq!(held(&fake).len(), 7);
    assert_eq!(book.numbers().await, (7, 0, 0));
}

#[tokio::test]
async fn a_refused_clear_does_not_stop_the_others_and_is_tried_again() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    let first = "attachments/2026-12-20/0000-copy";
    fake.refuse_to_clear(&[first]);

    let off = pass(&mut book, &store, false).await;

    assert_eq!((off.cleared, off.refused), (6, 1));
    assert!(off.why.unwrap().contains(first));
    assert_eq!(held(&fake), [first]);
    assert_eq!(book.numbers().await, (1, 1, 0));
    pass(&mut book, &store, true).await;
    assert_eq!(book.numbers().await, (7, 0, 0), "wanted again");

    fake.refuse_to_clear(&[]);
    assert_eq!(pass(&mut book, &store, false).await.cleared, 7);
    assert_eq!(book.numbers().await, (0, 0, 0));
}

#[tokio::test]
async fn refused_ones_do_not_keep_the_others_waiting_behind_the_limit() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    let all = held(&fake);
    let refused: Vec<&str> = all.iter().take(2).map(String::as_str).collect();
    fake.refuse_to_clear(&refused);

    for _ in 0..4 {
        sweep(&mut book, &store, false, 2).await.unwrap();
    }

    assert_eq!(held(&fake), refused);
}

#[tokio::test]
async fn a_clear_that_fails_stays_push_audits_own_and_the_others_go_on() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    fake.fail_to_clear(&[CASE]);

    let off = pass(&mut book, &store, false).await;

    assert_eq!((off.cleared, off.refused, off.failed), (6, 0, 1));
    assert!(off.why.unwrap().contains("503"));
    assert_eq!(book.numbers().await, (1, 0, 0));
    fake.fail_to_clear(&[]);
    assert_eq!(pass(&mut book, &store, false).await.cleared, 1);
    assert!(held(&fake).is_empty());
}

#[tokio::test]
async fn the_oldest_day_is_held_first_whatever_its_folder() {
    let (store, fake) = archive().await;
    let old = "attachments/2026-12-01/0000-copy";
    store.create(old, b"x".to_vec()).await.unwrap();
    sweep(&mut Memory::default(), &store, true, 1)
        .await
        .unwrap();
    assert_eq!(held(&fake), [old]);
}

#[tokio::test]
async fn a_refused_hold_that_an_operator_cleared_is_forgotten() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    fake.refuse_to_clear(&[CASE]);
    pass(&mut book, &store, false).await;
    assert_eq!(book.numbers().await, (1, 1, 0));

    fake.refuse_to_clear(&[]);
    by_hand(&fake, CASE, false).await;
    fake.refuse_to_clear(&[CASE]);
    let off = pass(&mut book, &store, false).await;

    assert_eq!((off.cleared, off.refused), (0, 0));
    assert_eq!(book.numbers().await, (0, 0, 0));
}

#[tokio::test]
async fn after_an_interrupted_clear_a_hold_is_not_taken_for_push_audits_own() {
    let (store, fake) = archive().await;
    let mut book = Memory::default();
    pass(&mut book, &store, true).await;
    // It cleared the hold, and stopped before it wrote that down. Then a person held the object.
    let case = key(&fake, CASE).await;
    book.clearing(&case).await.unwrap();
    by_hand(&fake, CASE, false).await;
    by_hand(&fake, CASE, true).await;

    pass(&mut book, &store, false).await;
    pass(&mut book, &store, false).await;

    assert_eq!(held(&fake), [CASE]);
    assert_eq!(book.numbers().await, (0, 0, 1));
}

#[tokio::test]
async fn the_holds_of_an_earlier_version_are_left_for_an_operator() {
    let (store, fake) = archive().await;
    pass(&mut Memory::default(), &store, true).await;
    let before = fake.hold_changes();
    // Nobody wrote down who set them.
    let mut book = Memory::default();

    let off = pass(&mut book, &store, false).await;

    assert_eq!(off, Swept::default());
    assert_eq!(fake.hold_changes(), before);
    assert_eq!(book.numbers().await, (0, 0, 7));
}

#[tokio::test]
async fn an_archive_without_legal_holds_refuses_a_hold_and_has_nothing_to_clear() {
    let (_, fake) = FakeVersionedBucket::store(Settings::default());
    let store = TrailStore::versioned(fake.clone(), fake);
    let wanted = sweep(&mut Memory::default(), &store, true, 10).await;
    let cleared = sweep(&mut Memory::default(), &store, false, 10).await;

    assert!(matches!(wanted, Err(RetentionError::NoHolder)));
    assert_eq!(cleared.unwrap(), Swept::default());
}

#[tokio::test]
async fn an_object_written_while_the_hold_is_on_is_held_at_once() {
    let (store, fake) = FakeVersionedBucket::store(Settings::azure());
    let holding = store.clone().holding(true);
    let not_holding = store.clone().holding(false);
    for (store, name) in [(&not_holding, "c"), (&store, "a"), (&holding, "b")] {
        let name = format!("days/0/2026-12-18/{name}");
        store.create(&name, b"x".to_vec()).await.unwrap();
    }
    assert_eq!(held(&fake), ["days/0/2026-12-18/b"]);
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
    let holding = store.clone().holding(true);
    for (store, name) in [(&store, "a"), (&holding, "b")] {
        let name = format!("days/0/2026-12-18/{name}");
        store.create(&name, b"x".to_vec()).await.unwrap();
    }
    assert_eq!(*log.0.lock().unwrap(), ["days/0/2026-12-18/b"]);
}
