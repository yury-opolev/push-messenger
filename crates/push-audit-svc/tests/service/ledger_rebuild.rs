//! Rebuilding the ledger from the archive, against PostgreSQL: the days the ledger lost come
//! back, a dry run changes nothing, and a drainer that holds the lock stops it.

use push_audit_svc::access::PgAccessLog;
use push_audit_svc::admin::AdminActions;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::ledger_rebuild::{Mode, Rebuild, RebuildFailure, operator};
use push_store::Connector;

use crate::admin_pg::{access_rows, admin_actor, export_input, finalized_days, trail_admin};
use crate::common::{Memory, day, memory, resume};
use crate::sink_state::{locked_drain, trail};
use crate::world::World;

/// Two days finalized in the archive and the ledger, then every ledger row deleted as the
/// owner, as a restore of the database to before the first day would.
async fn lost_ledger() -> (World, Memory) {
    let world = World::new().await;
    let memory = memory();
    let (drain, _archive) = finalized_days(&world, &memory).await;
    drain.close().await.unwrap();
    for table in ["audit_finalized_day", "audit_chain_start"] {
        sqlx::query(&format!("DELETE FROM messaging.{table}"))
            .execute(&world.owner)
            .await
            .unwrap();
    }
    (world, memory)
}

async fn ledger_rows(world: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM messaging.audit_finalized_day")
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

async fn rebuild(world: &World, memory: &Memory, mode: Mode) -> Result<usize, RebuildFailure> {
    let connector = Connector::from_options(world.drain_options());
    let access = PgAccessLog::new(connector, trail().version);
    let rebuild = Rebuild {
        stores: &memory.stores,
        shard: 0,
        access: &access,
        actor: operator(),
    };
    let mut drain = world.drain().await;
    let report = rebuild.run(&mut drain, mode).await;
    drain.close().await.unwrap();
    report.map(|report| report.plan.days.len())
}

#[tokio::test]
async fn a_dry_run_says_what_it_would_add_and_changes_no_ledger_row() {
    let (world, memory) = lost_ledger().await;

    let planned = rebuild(&world, &memory, Mode::DryRun).await.unwrap();

    assert_eq!(planned, 2);
    assert_eq!(ledger_rows(&world).await, 0);
    let rows = access_rows(&world).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["payload"]["action"], "rebuild_ledger");
    assert_eq!(rows[0]["actor"]["kind"], "admin");
}

#[tokio::test]
async fn applying_restores_the_days_so_the_drain_resumes_and_an_export_verifies() {
    let (world, memory) = lost_ledger().await;

    let added = rebuild(&world, &memory, Mode::Apply).await.unwrap();
    let again = rebuild(&world, &memory, Mode::Apply).await.unwrap();

    assert_eq!((added, again), (2, 0));
    assert_eq!(ledger_rows(&world).await, 2);
    let mut drain = world.drain().await;
    let recorded = drain
        .finalized_day(0, day("2026-12-20"))
        .await
        .unwrap()
        .unwrap();
    let manifest = crate::common::manifest(&memory.stores, &mut drain, day("2026-12-20")).await;
    assert_eq!(recorded.manifest, manifest.unwrap().hash());
    assert!(drain.chain_start(0).await.unwrap().is_some());
    drain.close().await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let admin = trail_admin(
        &world,
        &memory,
        directory.path(),
        crate::admin_pg::pg_access(&world),
    );
    let exported = admin
        .export(&admin_actor(), export_input(directory.path()))
        .await
        .unwrap();
    assert!(exported.finished.report.anchor.is_some());
    let (mut next, generation) = locked_drain(&world).await;
    resume(&memory.stores, &mut next, "2026-12-22", generation).await;
    let actions: Vec<_> = access_rows(&world)
        .await
        .iter()
        .map(|row| row["payload"]["action"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        actions
            .iter()
            .filter(|name| *name == "rebuild_ledger")
            .count(),
        2
    );
}

#[tokio::test]
async fn a_drainer_that_holds_the_lock_refuses_an_apply_and_nothing_is_added() {
    let (world, memory) = lost_ledger().await;
    let (_holder, _generation) = locked_drain(&world).await;

    let refused = rebuild(&world, &memory, Mode::Apply).await;

    assert!(matches!(refused, Err(RebuildFailure::DrainerRunning)));
    assert_eq!(ledger_rows(&world).await, 0);
}
