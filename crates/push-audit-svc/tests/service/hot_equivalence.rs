//! The hot store and the archive answer a query with the same lines, byte for byte.

use std::time::Duration;

use push_audit_svc::hot::archive_query::scan;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::query::{ActorRole, hot_lines};
use push_audit_svc::hot::{Hot, Query};
use uuid::Uuid;

use crate::common::day;
use crate::hot_fixture::{AGENT, ALICE, BOB, CAROL, FIRST, SECOND, finalized_days};
use crate::hot_world::HotWorld;

fn query(
    from: &str,
    to: &str,
    conversation: Option<u128>,
    actor: Option<(u128, ActorRole)>,
) -> Query {
    Query {
        from: day(from),
        to: day(to),
        conversation: conversation.map(Uuid::from_u128),
        actor: actor.map(|(actor, role)| (Uuid::from_u128(actor), role)),
    }
}

#[tokio::test]
async fn every_query_gives_the_same_lines_from_the_hot_store_and_from_the_archive() {
    let world = HotWorld::new().await;
    queries_agree(world.hot().await).await;
}

/// Every query gives the same lines from `hot` and from the archive, byte for byte.
pub async fn queries_agree(hot: Hot) {
    let fixture = finalized_days().await;
    let limits = Limits {
        days: 5,
        max_bytes: None,
    };
    let keeper = Keeper::new(hot.clone(), limits, Duration::ZERO, 0);
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    keeper
        .tick(&mut ledger, stores, day("2026-12-23"))
        .await
        .unwrap();
    let (all_from, all_to) = ("2026-12-20", "2026-12-22");
    let queries = [
        query(all_from, all_to, None, None),
        query(all_from, all_to, Some(FIRST), None),
        query(all_from, all_to, Some(SECOND), None),
        query(all_from, all_to, None, Some((ALICE, ActorRole::Author))),
        query(all_from, all_to, None, Some((BOB, ActorRole::Member))),
        query(all_from, all_to, None, Some((CAROL, ActorRole::Both))),
        query(all_from, all_to, None, Some((AGENT, ActorRole::Author))),
        query(
            "2026-12-21",
            "2026-12-22",
            None,
            Some((BOB, ActorRole::Member)),
        ),
        query(
            "2026-12-22",
            "2026-12-22",
            Some(FIRST),
            Some((BOB, ActorRole::Both)),
        ),
        query(
            "2026-12-20",
            "2026-12-21",
            Some(FIRST),
            Some((ALICE, ActorRole::Member)),
        ),
    ];

    for query in queries {
        let hot = hot_lines(hot.reader().as_ref(), &query).await.unwrap();
        let archive = scan(stores, &mut ledger, 0, &query).await.unwrap();

        assert!(!archive.is_empty(), "{query:?}");
        assert_eq!(hot, archive, "{query:?}");
    }
}

#[tokio::test]
async fn expiring_a_person_deletes_their_lines_and_leaves_the_member_results_to_what_remains() {
    let world = HotWorld::new().await;

    let counts = expiry_counts(world.hot().await).await;

    assert_eq!(counts, EXPIRED);
}

/// What expiring Alice before 2026-12-22 deletes and leaves: the lines deleted, the lines she
/// still wrote, and the lines Bob still sees as a member.
pub const EXPIRED: (u64, usize, usize) = (3, 1, 4);

/// Loads the three days, expires Alice before the last one, and counts: the lines deleted,
/// the lines Alice still wrote, and the lines Bob still sees as a member.
pub async fn expiry_counts(hot: Hot) -> (u64, usize, usize) {
    let fixture = finalized_days().await;
    let limits = Limits {
        days: 5,
        max_bytes: None,
    };
    let keeper = Keeper::new(hot.clone(), limits, Duration::ZERO, 0);
    let mut ledger = fixture.memory.ledger.clone();
    keeper
        .tick(&mut ledger, &fixture.memory.stores, day("2026-12-23"))
        .await
        .unwrap();

    let removed = hot
        .maintenance()
        .expire_subject(Uuid::from_u128(ALICE), day("2026-12-22"))
        .await
        .unwrap();

    let reader = hot.reader();
    let wrote = query(
        "2026-12-20",
        "2026-12-22",
        None,
        Some((ALICE, ActorRole::Author)),
    );
    let saw = query(
        "2026-12-20",
        "2026-12-22",
        None,
        Some((BOB, ActorRole::Member)),
    );
    let wrote = hot_lines(reader.as_ref(), &wrote).await.unwrap().len();
    let saw = hot_lines(reader.as_ref(), &saw).await.unwrap().len();
    (removed, wrote, saw)
}
