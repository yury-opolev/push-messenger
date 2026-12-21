//! An outbox row that holds no valid record is moved aside by the run loop, under the lease.
//! The trail records the gap, the bound frees the row once, and later records still drain.

use std::time::Duration;

use push_audit_svc::quarantine::{Unreadable, move_aside};
use push_audit_svc::{Settings, drain_until};
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::common::{memory, staged_lines};
use crate::sink_state::trail;
use crate::world::{World, queue};

/// Queues a row that is no record, counted in capacity shard 3 as a producer counts it.
async fn queue_unreadable(world: &World) -> i64 {
    sqlx::query("UPDATE messaging.audit_capacity SET queued = queued + 1 WHERE shard = 3")
        .execute(&world.owner)
        .await
        .unwrap();
    sqlx::query_scalar(
        "INSERT INTO messaging.audit_outbox \
         (occurred_at, kind, payload, config_version, capacity_shard) \
         VALUES (now(), 'x', 'not a record', 'v', 3) RETURNING id",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_run_loop_moves_an_unreadable_row_aside_and_the_trail_records_the_gap() {
    let world = World::new().await;
    let memory = memory();
    let unreadable = queue_unreadable(&world).await;
    queue(&mut world.owner.acquire().await.unwrap(), 1).await;
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();
    let settings = Settings {
        interval: Duration::from_millis(50),
        ..Settings::default()
    };

    let stopping = async {
        world.drained().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        shutdown.cancel();
    };
    let trail = trail();
    tokio::join!(
        drain_until(&connector, &memory.stores, &trail, settings, &shutdown),
        stopping
    );

    assert!(world.outbox().await.is_empty());
    let (payload, reason, detail): (String, String, String) = sqlx::query_as(
        "SELECT payload, reason, detail FROM messaging.audit_quarantine WHERE id = $1",
    )
    .bind(unreadable)
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(
        (payload.as_str(), reason.as_str()),
        ("not a record", "invalid_json")
    );
    assert!(!detail.is_empty());
    let freed: i64 =
        sqlx::query_scalar("SELECT freed FROM messaging.audit_capacity_freed WHERE shard = 3")
            .fetch_one(&world.owner)
            .await
            .unwrap();
    assert_eq!(freed, 1, "the row's place in the bound is freed once");
    let (quarantined, healthy): (i64, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT quarantined, healthy_until FROM messaging.audit_sink_state")
            .fetch_one(&world.owner)
            .await
            .unwrap();
    assert_eq!(quarantined, 1);
    assert!(
        healthy.is_some(),
        "the drain goes on and renews its heartbeat"
    );
    let lines = staged_lines(&memory.stores).await.unwrap();
    let gap = "\"kind\":\"outbox.quarantined\"";
    let noted: Vec<&String> = lines.iter().filter(|line| line.contains(gap)).collect();
    assert_eq!(noted.len(), 1, "{lines:?}");
    assert!(noted[0].contains(&format!("\"outbox_id\":{unreadable}")));
    assert!(
        !noted[0].contains("not a record"),
        "the trail keeps no payload"
    );
    assert!(lines.iter().any(|line| line.contains("opt_out.changed")));
}

#[tokio::test]
async fn a_former_drainer_cannot_move_a_row_and_a_row_that_is_gone_moves_nothing() {
    let world = World::new().await;
    let unreadable = queue_unreadable(&world).await;
    let mut former = world.drain().await;
    let old = former.try_lock().await.unwrap().unwrap();
    let mut current = world.drain().await;
    drop(former);
    let generation = loop {
        if let Some(generation) = current.try_lock().await.unwrap() {
            break generation;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let mut former = world.drain().await;
    let row = Unreadable {
        id: unreadable,
        label: "invalid_json",
        reason: "expected value".into(),
    };

    let fenced = move_aside(&mut former, &trail(), old, &row).await;
    assert!(fenced.is_err(), "{fenced:?}");
    assert_eq!(world.outbox().await, [unreadable]);

    assert!(
        move_aside(&mut current, &trail(), generation, &row)
            .await
            .unwrap()
    );
    assert!(
        !move_aside(&mut current, &trail(), generation, &row)
            .await
            .unwrap()
    );
    let queued: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM messaging.audit_outbox ORDER BY id")
            .fetch_all(&world.owner)
            .await
            .unwrap();
    assert_eq!(queued, ["outbox.quarantined"]);
    let drain_role = sqlx::PgPool::connect(&world.drain_url).await.unwrap();
    let payload = sqlx::query("SELECT payload FROM messaging.audit_quarantine")
        .fetch_all(&drain_role)
        .await;
    assert!(
        payload.is_err(),
        "the drain role cannot read what it moved aside"
    );
    let change = sqlx::query("DELETE FROM messaging.audit_quarantine")
        .execute(&drain_role)
        .await;
    assert!(change.is_err());
}
