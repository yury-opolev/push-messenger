//! The drain against PostgreSQL: the roles' privileges, snapshot-eligible order, the
//! single drainer and its lease.

use push_audit::Hash;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::ledger::{ChainStart, FinalizedDay, Ledger};
use sqlx::{Connection, PgConnection};

use crate::world::{World, ack, queue, ready_ids};

async fn privilege(world: &World, role: &str, object: &str, privilege: &str) -> bool {
    let function = if object.ends_with("_seq") {
        "has_sequence_privilege"
    } else {
        "has_table_privilege"
    };
    sqlx::query_scalar(&format!("SELECT {function}($1, $2, $3)"))
        .bind(role)
        .bind(object)
        .bind(privilege)
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

async fn column_privilege(world: &World, table: &str, column: &str) -> bool {
    sqlx::query_scalar("SELECT has_column_privilege($1, $2, $3, 'SELECT')")
        .bind("push_audit_drain")
        .bind(format!("messaging.{table}"))
        .bind(column)
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn after_two_migrations_the_runtime_role_only_queues_and_the_drain_role_only_drains() {
    let world = World::new().await;
    world.migrate().await;
    let outbox = "messaging.audit_outbox";
    let lease = "messaging.audit_drain_lease";

    let mut runtime = vec![];
    for wanted in ["INSERT", "SELECT", "UPDATE", "DELETE"] {
        runtime.push(privilege(&world, "push_runtime", outbox, wanted).await);
    }
    for wanted in ["USAGE", "UPDATE"] {
        let sequence = "messaging.audit_outbox_id_seq";
        runtime.push(privilege(&world, "push_runtime", sequence, wanted).await);
    }
    runtime.push(privilege(&world, "push_runtime", lease, "SELECT").await);
    assert_eq!(runtime, [true, false, false, false, true, false, false]);
    let mut drain = vec![];
    for (object, wanted) in [
        (outbox, "SELECT"),
        (outbox, "DELETE"),
        (outbox, "INSERT"),
        (outbox, "UPDATE"),
        (lease, "UPDATE"),
        ("messaging.conversation", "SELECT"),
        ("messaging.audit_sink_state", "SELECT"),
        ("messaging.audit_agent_client", "SELECT"),
        ("messaging.audit_agent_client", "INSERT"),
        ("messaging.audit_agent_batch", "SELECT"),
    ] {
        drain.push(privilege(&world, "push_audit_drain", object, wanted).await);
    }
    assert_eq!(
        drain,
        [
            true, true, true, false, true, false, true, true, false, false
        ]
    );
    let owners = "agent_owner";
    assert!(column_privilege(&world, owners, "agent_user_id").await);
    assert!(!column_privilege(&world, owners, "owner_user_id").await);
    let mut runtime = PgConnection::connect(&world.runtime_url).await.unwrap();
    sqlx::query(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'opt_out.changed', '{}', 'v')",
    )
    .execute(&mut runtime)
    .await
    .unwrap();
    let read = sqlx::query("SELECT count(*) FROM messaging.audit_outbox")
        .execute(&mut runtime)
        .await;
    assert!(read.unwrap_err().to_string().contains("permission denied"));
}

#[tokio::test]
async fn the_drain_role_keeps_the_retention_state_and_reads_the_deletions() {
    let world = World::new().await;
    let mut wanted = vec![];
    for (object, right) in [
        ("messaging.deleted_user", "SELECT"),
        ("messaging.deleted_user", "INSERT"),
        ("messaging.audit_deleted_account", "SELECT"),
        ("messaging.audit_deleted_account", "DELETE"),
        ("messaging.audit_deleted_subject", "UPDATE"),
        ("messaging.audit_expired_day", "INSERT"),
        ("messaging.audit_expired_day", "DELETE"),
        ("messaging.audit_hold_state", "UPDATE"),
        ("messaging.audit_version_hold", "DELETE"),
        ("messaging.audit_retention_pass", "UPDATE"),
        ("messaging.audit_retention_pass", "DELETE"),
    ] {
        wanted.push(privilege(&world, "push_audit_drain", object, right).await);
    }

    assert_eq!(
        wanted,
        [
            true, false, true, false, true, true, false, true, true, true, false
        ]
    );
    for object in [
        "messaging.audit_version_hold",
        "messaging.audit_retention_pass",
    ] {
        assert!(!privilege(&world, "push_runtime", object, "SELECT").await);
    }
}

#[tokio::test]
async fn rows_are_drained_in_snapshot_eligible_order_so_ids_may_go_down_along_the_chain() {
    let world = World::new().await;
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    let mut early = world.owner.begin().await.unwrap();
    let mut late = world.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *early)
        .await
        .unwrap();
    let first = queue(&mut late, 1).await;
    let second = queue(&mut early, 2).await;
    early.commit().await.unwrap();

    let mut chain = ready_ids(&mut drain).await;
    assert_eq!(
        chain,
        [second],
        "the older transaction's row is final first"
    );
    ack(&mut drain, &chain, generation).await.unwrap();
    let mut open = world.owner.begin().await.unwrap();
    let third = queue(&mut open, 3).await;
    late.commit().await.unwrap();
    let mut after = world.owner.acquire().await.unwrap();
    let fourth = queue(&mut after, 4).await;
    let ready = ready_ids(&mut drain).await;
    assert_eq!(ready, [first], "a row behind a running transaction waits");
    ack(&mut drain, &ready, generation).await.unwrap();
    chain.extend(ready);
    open.commit().await.unwrap();
    chain.extend(ready_ids(&mut drain).await);

    assert_eq!(chain, [second, first, third, fourth]);
    assert!(
        second > first,
        "a lower id follows a higher one in the chain"
    );
}

#[tokio::test]
async fn only_one_drainer_holds_the_lock_and_each_holder_raises_the_generation() {
    let world = World::new().await;
    let mut first = world.drain().await;
    let mut second = world.drain().await;

    assert_eq!(first.try_lock().await.unwrap(), Some(1));
    assert_eq!(second.try_lock().await.unwrap(), None);
    first.close().await.unwrap();

    // The server releases the lock when the closed session's backend exits, a moment later.
    let mut taken = None;
    for _ in 0..100 {
        taken = second.try_lock().await.unwrap();
        if taken.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(taken, Some(2));
}

#[tokio::test]
async fn a_drainer_whose_generation_was_replaced_cannot_acknowledge() {
    let world = World::new().await;
    let mut owner = world.owner.acquire().await.unwrap();
    let row = queue(&mut owner, 1).await;
    let mut first = world.drain().await;
    let old = first.try_lock().await.unwrap().unwrap();
    first.close().await.unwrap();
    let mut second = world.drain().await;
    let new = second.try_lock().await.unwrap().unwrap();
    let mut stale = world.drain().await;

    let fenced = ack(&mut stale, &[row], old).await;

    assert!(
        matches!(fenced, Err(ArchiveError::Fenced { held, current }) if (held, current) == (old, new))
    );
    assert_eq!(world.outbox().await, [row]);
    ack(&mut second, &[row], new).await.unwrap();
    assert!(world.outbox().await.is_empty());
}

fn finalized(parts: &[&str], generation: i64, manifest: u8) -> FinalizedDay {
    FinalizedDay {
        shard: 0,
        day: "2026-12-20".parse().unwrap(),
        manifest: Hash([manifest; 32]),
        generation,
        parts: parts.iter().map(|part| part.to_string()).collect(),
    }
}

#[tokio::test]
async fn a_day_is_finalized_only_with_every_acknowledged_part_and_only_once() {
    let world = World::new().await;
    let mut owner = world.owner.acquire().await.unwrap();
    let (one, two) = (queue(&mut owner, 1).await, queue(&mut owner, 2).await);
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    ack(&mut drain, &[one], generation).await.unwrap();

    let short = drain.finalize(&finalized(&[], generation, 1)).await;
    assert!(matches!(short, Err(ArchiveError::Refused(_))), "{short:?}");
    let whole = finalized(&["part-1"], generation, 1);
    drain.finalize(&whole).await.unwrap();
    drain.finalize(&whole).await.unwrap();
    let other = drain.finalize(&finalized(&["part-1"], generation, 2)).await;
    assert!(matches!(other, Err(ArchiveError::Differs(_))));

    let late = ack(&mut drain, &[two], generation).await;
    assert!(matches!(late, Err(ArchiveError::Refused(_))), "{late:?}");
    assert_eq!(world.outbox().await, [two], "a refused part keeps its rows");
    ack(&mut drain, &[one], generation).await.unwrap();
    let day = "2026-12-20".parse().unwrap();
    assert_eq!(drain.latest_day(0).await.unwrap(), Some(whole.clone()));
    assert_eq!(drain.finalized_day(0, day).await.unwrap(), Some(whole));
    assert_eq!(
        drain.finalized_day(0, day.next().unwrap()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_former_drainer_cannot_finalize_a_day() {
    let world = World::new().await;
    let mut first = world.drain().await;
    let old = first.try_lock().await.unwrap().unwrap();
    first.close().await.unwrap();
    let mut second = world.drain().await;
    let new = second.try_lock().await.unwrap().unwrap();
    let mut former = world.drain().await;

    let fenced = former.finalize(&finalized(&[], old, 1)).await;

    assert!(matches!(fenced, Err(ArchiveError::Fenced { .. })));
    assert_eq!(second.latest_day(0).await.unwrap(), None);
    second.finalize(&finalized(&[], new, 1)).await.unwrap();
}

#[tokio::test]
async fn an_unreadable_record_stops_the_batch_and_stays_queued_for_the_run_loop() {
    let world = World::new().await;
    sqlx::query(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'x', '{\"v\":\"no record\"}', 'v')",
    )
    .execute(&world.owner)
    .await
    .unwrap();
    let mut drain = world.drain().await;

    let refused = drain.ready(10).await.err().unwrap();

    assert!(
        refused
            .to_string()
            .contains("does not hold a valid record (invalid_record)"),
        "{refused}"
    );
    assert_eq!(world.outbox().await.len(), 1);
}

#[tokio::test]
async fn the_chain_start_is_recorded_once_under_the_lease_and_acked_parts_are_listed() {
    let world = World::new().await;
    let mut owner = world.owner.acquire().await.unwrap();
    let row = queue(&mut owner, 1).await;
    let mut first = world.drain().await;
    let old = first.try_lock().await.unwrap().unwrap();
    first.close().await.unwrap();
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    let start = |text: &str, genesis: u8| ChainStart {
        shard: 0,
        day: text.parse().unwrap(),
        genesis: Hash([genesis; 32]),
    };

    assert_eq!(drain.chain_start(0).await.unwrap(), None);
    let fenced = drain.start_chain(start("2026-12-20", 1), old).await;
    assert!(matches!(fenced, Err(ArchiveError::Fenced { .. })));
    let recorded = drain.start_chain(start("2026-12-20", 1), generation).await;
    assert_eq!(recorded.unwrap(), start("2026-12-20", 1));
    let again = drain.start_chain(start("2026-12-22", 2), generation).await;
    assert_eq!(
        again.unwrap(),
        start("2026-12-20", 1),
        "the first start counts"
    );
    assert_eq!(
        drain.chain_start(0).await.unwrap(),
        Some(start("2026-12-20", 1))
    );

    ack(&mut drain, &[row], generation).await.unwrap();
    let day = "2026-12-20".parse().unwrap();
    assert_eq!(
        drain.acked_parts(0).await.unwrap(),
        [(day, format!("part-{row}"))]
    );
    assert!(drain.acked_parts(1).await.unwrap().is_empty());
}
