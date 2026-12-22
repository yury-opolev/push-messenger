//! Rebuilding the ledger from the archive, against PostgreSQL: the days the ledger lost come
//! back, a dry run changes nothing, and a drainer that holds the lock stops it.

use push_audit::{Segment, canonical_json, decode_line};
use push_audit_svc::access::PgAccessLog;
use push_audit_svc::admin::AdminActions;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::archive::objects::read_object;
use push_audit_svc::ledger_rebuild::{Mode, Rebuild, RebuildFailure, Report, operator};
use push_store::Connector;

use crate::admin_pg::{access_rows, admin_actor, export_input, finalized_days, trail_admin};
use crate::common::{Memory, day, memory, resume};
use crate::sink_state::{locked_drain, trail};
use crate::world::{World, queue};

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

async fn rebuild(world: &World, memory: &Memory, mode: Mode) -> Result<Report, RebuildFailure> {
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
    report
}

#[tokio::test]
async fn a_dry_run_says_what_it_would_add_and_changes_no_ledger_row() {
    let (world, memory) = lost_ledger().await;

    let planned = rebuild(&world, &memory, Mode::DryRun).await.unwrap();

    assert_eq!(planned.plan.days.len(), 2);
    assert_eq!(ledger_rows(&world).await, 0);
    let rows = access_rows(&world).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["payload"]["action"], "rebuild_ledger");
    assert_eq!(rows[0]["actor"]["kind"], "admin");
}

#[tokio::test]
async fn applying_restores_the_days_so_the_drain_resumes_and_an_export_verifies() {
    let (world, memory) = lost_ledger().await;

    let added = rebuild(&world, &memory, Mode::Apply)
        .await
        .unwrap()
        .plan
        .days
        .len();
    let again = rebuild(&world, &memory, Mode::Apply)
        .await
        .unwrap()
        .plan
        .days
        .len();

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

/// Puts every archived record of the two days back into the outbox, as a database restored to
/// before they were drained holds them. Returns how many. Call it before the ledger is lost.
async fn requeue_archived(world: &World, memory: &Memory) -> usize {
    let mut drain = world.drain().await;
    let mut requeued = 0;
    for text in ["2026-12-20", "2026-12-21"] {
        let manifest = crate::common::manifest(&memory.stores, &mut drain, day(text))
            .await
            .unwrap();
        let segment = Segment {
            day: day(text),
            shard: 0,
        };
        for listed in manifest.objects {
            let object = read_object(&memory.stores, segment, &listed.name)
                .await
                .unwrap();
            for line in object.text.lines() {
                let record = decode_line(line).unwrap().record;
                let payload = canonical_json(&serde_json::to_value(&record).unwrap()).unwrap();
                sqlx::query(
                    "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(record.occurred_at.0)
                .bind(record.body.kind().as_str())
                .bind(payload)
                .bind(&record.config_version)
                .execute(&world.owner)
                .await
                .unwrap();
                requeued += 1;
            }
        }
    }
    drain.close().await.unwrap();
    requeued
}

#[tokio::test]
async fn rows_the_restored_days_already_hold_leave_the_outbox_so_they_are_not_drained_twice() {
    let world = World::new().await;
    let memory = memory();
    let (drain, _archive) = finalized_days(&world, &memory).await;
    drain.close().await.unwrap();
    let requeued = requeue_archived(&world, &memory).await;
    for table in ["audit_finalized_day", "audit_chain_start"] {
        sqlx::query(&format!("DELETE FROM messaging.{table}"))
            .execute(&world.owner)
            .await
            .unwrap();
    }
    let mut owner = world.owner.acquire().await.unwrap();
    let unrelated = queue(&mut owner, 9).await;
    drop(owner);

    let dry = rebuild(&world, &memory, Mode::DryRun).await.unwrap();
    let before = world.outbox().await.len();
    let others = "SELECT id FROM messaging.audit_outbox WHERE kind <> 'audit.access' ORDER BY id";
    let applied = rebuild(&world, &memory, Mode::Apply).await.unwrap();

    assert!(requeued > 0);
    assert_eq!(
        (dry.outbox_rows, applied.outbox_rows),
        (requeued as u64, requeued as u64)
    );
    assert_eq!(
        before,
        requeued + 2,
        "the records, the unrelated one and the dry run's access"
    );
    let left: Vec<i64> = sqlx::query_scalar(others)
        .fetch_all(&world.owner)
        .await
        .unwrap();
    assert_eq!(left, [unrelated]);
}

#[tokio::test]
async fn matching_a_big_outbox_reads_it_once_and_counts_exactly_the_archived_records() {
    let world = World::new().await;
    let rows: Vec<String> = sqlx::query_scalar(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         SELECT now(), 'chat.message', \
                format('{\"actor\":{\"id\":\"%s\"},\"id\":\"%s\"}', gen_random_uuid(), gen_random_uuid()), 'c' \
         FROM generate_series(1, 20000) RETURNING payload",
    )
    .fetch_all(&world.owner)
    .await
    .unwrap();
    let id = |payload: &String| {
        let value: serde_json::Value = serde_json::from_str(payload).unwrap();
        value["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap()
    };
    let mut archived: Vec<uuid::Uuid> = rows.iter().take(15000).map(id).collect();
    let actors: Vec<uuid::Uuid> = (0..5000).map(|_| uuid::Uuid::new_v4()).collect();
    archived.extend(actors);
    let mut drain = world.drain().await;

    let started = std::time::Instant::now();
    let found = drain.archived_in_outbox(&archived).await.unwrap();

    assert_eq!(found, 15000);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
