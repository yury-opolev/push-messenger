//! Which months are held, against a fake Azure container.

use std::sync::Arc;

use super::*;
use crate::retention::hold::tests::Memory;
use crate::sink::VersionedBucket;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};

fn month(text: &str) -> Month {
    text.parse().unwrap()
}

/// An archive with an object in each of three months.
async fn archive(settings: Settings) -> (TrailStore, Arc<FakeVersionedBucket>) {
    let (store, fake) = FakeVersionedBucket::store(settings);
    for name in [
        "days/0/2026-10-31/part-0",
        "days/0/2026-11-30/part-0",
        "attachments/2026-12-01/copy",
    ] {
        store.create(name, b"x".to_vec()).await.unwrap();
    }
    (store, fake)
}

fn all() -> [Month; 3] {
    [month("2026-10"), month("2026-11"), month("2026-12")]
}

#[tokio::test]
async fn a_month_is_held_by_a_known_hold_or_by_one_that_is_found_now() {
    let (store, fake) = archive(Settings::azure()).await;
    let name = "days/0/2026-11-30/part-0";
    let version = fake.versions(name).await.unwrap()[0].version.clone();
    fake.set_hold(name, &version, true).await.unwrap();
    let mut book = Memory::default();
    let known = ("days/0/2026-10-31/part-0".to_string(), "1".to_string());
    let day = "2026-10-31".parse().unwrap();
    book.note(&known, day, true).await.unwrap();

    let held = HeldMonths::new(&mut book, &store).of(&all()).await.unwrap();

    assert_eq!(held, BTreeSet::from([month("2026-10"), month("2026-11")]));
    let counts = book.counts().await.unwrap();
    assert_eq!(
        (counts.own, counts.not_own),
        (1, 1),
        "the new one is in the book"
    );
}

#[tokio::test]
async fn the_archive_is_listed_once_for_all_months_of_a_pass() {
    let (store, fake) = archive(Settings::azure()).await;
    let mut book = Memory::default();
    let before = fake.lists();
    let mut months = HeldMonths::new(&mut book, &store);
    for _ in 0..3 {
        assert!(months.of(&all()).await.unwrap().is_empty());
    }
    assert_eq!(fake.lists() - before, 4, "each folder once");
}

#[tokio::test]
async fn an_archive_without_legal_holds_is_not_asked() {
    let (store, fake) = archive(Settings::default()).await;
    let before = fake.lists();
    let mut book = Memory::default();
    let held = HeldMonths::new(&mut book, &store).of(&all()).await.unwrap();
    assert!(held.is_empty());
    assert_eq!(fake.lists(), before);
}
