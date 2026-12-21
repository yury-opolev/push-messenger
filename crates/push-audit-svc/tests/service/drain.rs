//! The drain against PostgreSQL: the roles' privileges, snapshot-eligible order, the
//! single drainer and its lease.

use push_audit_svc::drain::DrainError;
use sqlx::{Connection, PgConnection};

use crate::world::{World, queue, ready_ids};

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
    ] {
        drain.push(privilege(&world, "push_audit_drain", object, wanted).await);
    }
    assert_eq!(drain, [true, true, false, false, true, false, false]);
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
    drain.remove(&chain, generation).await.unwrap();
    let mut open = world.owner.begin().await.unwrap();
    let third = queue(&mut open, 3).await;
    late.commit().await.unwrap();
    let mut after = world.owner.acquire().await.unwrap();
    let fourth = queue(&mut after, 4).await;
    let ready = ready_ids(&mut drain).await;
    assert_eq!(ready, [first], "a row behind a running transaction waits");
    drain.remove(&ready, generation).await.unwrap();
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

    assert_eq!(second.try_lock().await.unwrap(), Some(2));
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

    let fenced = stale.remove(&[row], old).await;

    assert!(
        matches!(fenced, Err(DrainError::Fenced { held, current }) if (held, current) == (old, new))
    );
    assert_eq!(world.outbox().await, [row]);
    assert_eq!(second.remove(&[row], new).await.unwrap(), 1);
}

#[tokio::test]
async fn an_unreadable_record_stops_the_drain_and_stays_queued() {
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
        refused.to_string().contains("does not hold a valid record"),
        "{refused}"
    );
    assert_eq!(world.outbox().await.len(), 1);
}
