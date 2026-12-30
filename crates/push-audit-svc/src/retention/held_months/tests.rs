//! Which months are held, against a fake Azure container.

use std::sync::Arc;

use super::*;
use crate::sink::fake_bucket::{FakeVersionedBucket, Settings};
use crate::sink::{LegalHold, VersionedBucket};

fn months(texts: &[&str]) -> Vec<Month> {
    texts.iter().map(|text| text.parse().unwrap()).collect()
}

const ALL: [&str; 4] = ["2026-09", "2026-10", "2026-11", "2026-12"];

/// An archive with an object in each of three months, of which the one in November is held.
async fn archive(settings: Settings) -> (TrailStore, Arc<FakeVersionedBucket>) {
    let (store, fake) = FakeVersionedBucket::store(settings);
    let november = "days/0/2026-11-30/part-0";
    for name in [
        "days/0/2026-10-31/part-0",
        november,
        "attachments/2026-12-01/copy",
    ] {
        store.create(name, b"x".to_vec()).await.unwrap();
    }
    let version = fake.versions(november).await.unwrap()[0].version.clone();
    fake.set_hold(november, &version, true).await.unwrap();
    (store, fake)
}

#[tokio::test]
async fn a_held_object_keeps_its_month_and_the_one_before() {
    let (store, _) = archive(Settings::azure()).await;
    let held = HeldMonths::new(&store).of(&months(&ALL)).await.unwrap();
    let held: Vec<Month> = held.into_iter().collect();
    assert_eq!(held, months(&["2026-10", "2026-11"]));
}

#[tokio::test]
async fn one_list_serves_many_accounts_and_is_made_again_when_it_is_old() {
    let (store, fake) = archive(Settings::azure()).await;
    let before = fake.lists();
    let mut held = HeldMonths::new(&store);
    assert!(held.of(&[]).await.unwrap().is_empty());
    assert_eq!(fake.lists(), before, "no key would go");
    for _ in 0..3 {
        held.of(&months(&ALL)).await.unwrap();
    }
    assert_eq!(fake.lists() - before, 4, "each folder once");

    held.held.as_mut().unwrap().0 = Instant::now().checked_sub(FRESH).unwrap();
    held.of(&months(&ALL)).await.unwrap();
    assert_eq!(fake.lists() - before, 8);
}

#[tokio::test]
async fn an_archive_without_legal_holds_keeps_no_month() {
    let (_, fake) = archive(Settings::default()).await;
    let store = TrailStore::versioned(fake.clone(), fake.clone());
    let before = fake.lists();
    assert!(
        HeldMonths::new(&store)
            .of(&months(&ALL))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fake.lists(), before);
}
