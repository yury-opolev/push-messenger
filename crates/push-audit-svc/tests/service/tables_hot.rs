//! The hot store over Azure Table Storage (Azurite), against the same checks as PostgreSQL,
//! and the checks that only tables have: lines kept by reference and keepers in two processes.

use std::time::Duration;

use push_audit::record::{Actor, ActorKind, AuditRecord, Member};
use push_audit_svc::archive::Queued;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::load::load_day;
use push_audit_svc::hot::tables::store::{ANY, Entity, Filter, Operation};
use push_audit_svc::hot::{Hot, HotError, Query};
use uuid::Uuid;

use crate::common::{at, day, memory, record, resume};
use crate::tables_world::TablesWorld;
use crate::{admin_load, hot_equivalence, hot_prune, hot_rebuild};

/// The hot store over a new Azurite account, and the world that keeps it alive. Its stores
/// are empty: the checks that need lines by reference build their own.
async fn tables() -> (TablesWorld, Hot) {
    let world = TablesWorld::new().await;
    let hot = world.hot(&memory().stores);
    (world, hot)
}

/// An empty hot store on the account of `world`, for the next check of a test.
async fn fresh(world: &TablesWorld) -> Hot {
    world.wipe().await;
    world.hot(&memory().stores)
}

#[tokio::test]
async fn every_query_gives_the_same_lines_from_tables_and_from_the_archive() {
    let (_world, hot) = tables().await;
    hot_equivalence::queries_agree(hot).await;
}

#[tokio::test]
async fn expiring_a_person_leaves_tables_as_it_leaves_postgres() {
    let (_world, hot) = tables().await;

    let counts = hot_equivalence::expiry_counts(hot).await;

    assert_eq!(counts, hot_equivalence::EXPIRED);
}

#[tokio::test]
async fn tables_prune_as_postgres_does() {
    let (world, hot) = tables().await;
    hot_prune::stays_until_loaded_then_goes(hot).await;
    let hot = fresh(&world).await;
    hot_prune::size_limit_drops_the_oldest(hot).await;
    let hot = fresh(&world).await;
    hot_prune::a_loan_stays_until_over(hot).await;
    let hot = fresh(&world).await;
    hot_prune::an_expired_loan_is_dropped_only_if_still_expired(hot).await;
}

#[tokio::test]
async fn tables_load_and_rebuild_as_postgres_does() {
    let (world, hot) = tables().await;
    hot_rebuild::dropped_days_load_again(hot, world.wipe()).await;
    let hot = fresh(&world).await;
    hot_rebuild::a_tampered_object_stops_the_load(hot).await;
    let hot = fresh(&world).await;
    hot_rebuild::fenced_lines_do_not_survive(hot).await;
    let hot = fresh(&world).await;
    hot_rebuild::a_held_day_is_skipped(hot).await;
    let hot = fresh(&world).await;
    hot_rebuild::two_loaders_leave_the_day_whole(hot).await;
}

#[tokio::test]
async fn a_load_over_tables_makes_a_loan_the_admin_path_can_extend() {
    let (_world, hot) = tables().await;
    admin_load::a_load_brings_the_days_back_as_a_loan(hot).await;
}

#[tokio::test]
async fn a_day_that_another_process_loads_is_skipped_until_its_lease_is_given_up() {
    let world = TablesWorld::new().await;
    let fixture = crate::hot_fixture::finalized_days().await;
    let stores = &fixture.memory.stores;
    let (mine, theirs) = (world.hot(stores), world.hot(stores));
    let target = day("2026-12-21");
    mine.maintenance()
        .ensure_days(target, target)
        .await
        .unwrap();
    let mut ledger = fixture.memory.ledger.clone();
    let recorded = ledger.finalized_day(0, target).await.unwrap().unwrap();

    let lease = mine.maintenance().try_lock_day(target).await.unwrap();
    let skipped = load_day(stores, &recorded, &theirs).await.unwrap();
    drop(lease);
    let loaded = loop {
        if let Some(loaded) = load_day(stores, &recorded, &theirs).await.unwrap() {
            break loaded;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    assert_eq!(skipped, None);
    assert_eq!(loaded, u64::try_from(fixture.counts[1]).unwrap());
    let marked = mine.reader().loaded_days(target, target).await.unwrap();
    assert_eq!(marked.len(), 1);
}

/// A day with one record that lists 1 500 members: its line is far over 64 KiB.
async fn day_with_a_big_line() -> crate::hot_fixture::Fixture {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    let members: Vec<Member> = (1..=1500)
        .map(|number| Member {
            id: Uuid::from_u128(number),
            kind: ActorKind::Person,
            role: None,
        })
        .collect();
    let big = AuditRecord {
        actor: Actor::person(Uuid::from_u128(1)),
        conversation_id: Some(Uuid::from_u128(101)),
        members_at_time: Some(members),
        ..record(1)
    };
    let small = AuditRecord {
        conversation_id: Some(Uuid::from_u128(101)),
        ..record(2)
    };
    archive.roll(&mut ledger, day("2026-12-20")).await.unwrap();
    let queued = vec![
        Queued { id: 1, record: big },
        Queued {
            id: 2,
            record: small,
        },
    ];
    archive
        .append(queued, at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-12-21")).await.unwrap();
    crate::hot_fixture::Fixture {
        memory,
        counts: [2, 0, 0],
    }
}

#[tokio::test]
async fn a_line_over_64_kib_is_kept_by_reference_and_reads_back_byte_for_byte() {
    let world = TablesWorld::new().await;
    let fixture = day_with_a_big_line().await;
    let hot = world.hot(&fixture.memory.stores);
    let keeper = Keeper::new(
        hot.clone(),
        Limits {
            days: 5,
            max_bytes: None,
        },
        Duration::ZERO,
        0,
    );
    let mut ledger = fixture.memory.ledger.clone();
    keeper
        .tick(&mut ledger, &fixture.memory.stores, day("2026-12-21"))
        .await
        .unwrap();
    let all = Query {
        from: day("2026-12-20"),
        to: day("2026-12-20"),
        conversation: None,
        actor: None,
    };

    let from_tables = hot.reader().day_lines(day("2026-12-20"), 0).await.unwrap();
    let archive =
        push_audit_svc::hot::archive_query::scan(&fixture.memory.stores, &mut ledger, 0, &all)
            .await
            .unwrap();

    assert_eq!(from_tables, archive);
    assert!(from_tables.iter().any(|line| line.len() > 64 * 1024));
    let store = world.store();
    let table = "pushauditc202612";
    let kept = store.query(table, &Filter::new()).await.unwrap();
    let by_reference: Vec<&Entity> = kept
        .iter()
        .filter(|entity| entity.text("Ref").is_some())
        .collect();
    assert_eq!(kept.len(), 2);
    assert_eq!(by_reference.len(), 1);
    assert!(by_reference[0].text("Line").is_none());

    let wrong =
        Entity::new(&by_reference[0].partition, &by_reference[0].row).with("Sha", "0".repeat(64));
    store
        .transact(
            table,
            &wrong.partition,
            &[Operation::merge(wrong.clone(), ANY)],
        )
        .await
        .unwrap();
    let tampered = hot.reader().day_lines(day("2026-12-20"), 0).await;
    assert!(
        matches!(tampered, Err(HotError::Unreadable(_))),
        "{tampered:?}"
    );
}
