//! The bound of the outbox under contention, a transaction held across the heartbeat's end,
//! and rows removed by hand, against PostgreSQL.

use std::time::Duration;

use push_audit_svc::sink_state::{Beat, beat, notice};
use push_domain::audit::AuditTx;
use push_domain::{Store, Tx};

use crate::common::record;
use crate::sink_state::{
    counted_rows, counts, locked_drain, offer, outages, pulse, runtime, trail,
};
use crate::world::{World, ack};

#[tokio::test]
async fn producers_of_many_records_and_a_drain_between_them_never_deadlock() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    for _ in 0..4 {
        offer(&runtime, 2, true).await;
    }
    let mut producers = Vec::new();
    for subject in 0..2 {
        let runtime = runtime.clone();
        producers.push(tokio::spawn(async move {
            let mut tx = runtime.begin().await?;
            for _ in 0..3 {
                tx.queue_audit_record(&record(subject), Some(2)).await?;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            tx.commit().await
        }));
    }

    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        ack(&mut drain, &counted_rows(&world).await, generation)
            .await
            .unwrap();
        beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    }

    for producer in producers {
        producer.await.unwrap().expect("no producer is rolled back");
    }
    let (waiting, _, rows) = counts(&world).await;
    assert_eq!(waiting, rows, "the count matches the rows that wait");
    assert!(waiting <= 2);
}

#[tokio::test]
async fn a_send_held_open_across_the_end_of_the_heartbeat_is_not_admitted() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    let short = Beat {
        generation,
        healthy_for: Duration::from_millis(800),
    };
    beat(&mut drain, &trail(), short).await.unwrap();

    let mut tx = runtime.begin().await.unwrap();
    assert!(
        tx.audit_sink_admits(32).await.unwrap(),
        "the heartbeat holds"
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let later = tx.audit_sink_admits(32).await.unwrap();
    tx.rollback().await.unwrap();

    assert!(!later, "the heartbeat ended while the transaction was open");
}

#[tokio::test]
async fn a_row_deleted_by_hand_frees_its_capacity_once() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    assert!(offer(&runtime, 1, true).await);
    let rows = counted_rows(&world).await;

    sqlx::query("DELETE FROM messaging.audit_outbox WHERE id = ANY($1)")
        .bind(&rows)
        .execute(&world.owner)
        .await
        .unwrap();
    ack(&mut drain, &rows, generation).await.unwrap();

    assert_eq!(counts(&world).await, (0, 0, 0));
    assert!(offer(&runtime, 1, true).await, "room again");
    assert_eq!(counts(&world).await, (1, 0, 1), "freed once, not twice");
}

#[tokio::test]
async fn removing_an_unreadable_row_frees_it_and_states_the_gap() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    assert!(offer(&runtime, 1, true).await);
    let row = counted_rows(&world).await[0];

    let removed: bool = sqlx::query_scalar("SELECT messaging.audit_remove_unreadable($1)")
        .bind(row)
        .fetch_one(&world.owner)
        .await
        .unwrap();
    let again: bool = sqlx::query_scalar("SELECT messaging.audit_remove_unreadable($1)")
        .bind(row)
        .fetch_one(&world.owner)
        .await
        .unwrap();
    let mut connection = runtime.pool().acquire().await.unwrap();
    let forbidden = sqlx::query("SELECT messaging.audit_remove_unreadable(1)")
        .execute(&mut *connection)
        .await;

    assert!(removed && !again);
    assert!(
        forbidden
            .unwrap_err()
            .to_string()
            .contains("permission denied")
    );
    assert_eq!(counts(&world).await, (0, 1, 0));
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    let reported = outages(&mut drain).await;
    assert_eq!((reported[0].buffered, reported[0].refused), (0, 1));
}

#[tokio::test]
async fn a_send_that_waited_for_the_shard_past_the_heartbeat_is_not_admitted() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    let short = Beat {
        generation,
        healthy_for: Duration::from_millis(800),
    };
    beat(&mut drain, &trail(), short).await.unwrap();
    let mut holder = runtime.begin().await.unwrap();
    assert!(
        holder.audit_sink_admits(1).await.unwrap(),
        "holds the only shard"
    );

    let waiting = {
        let runtime = runtime.clone();
        tokio::spawn(async move {
            let mut tx = runtime.begin().await.unwrap();
            let started = std::time::Instant::now();
            let admitted = tx.audit_sink_admits(1).await.unwrap();
            tx.rollback().await.unwrap();
            (admitted, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(1200)).await;
    holder.rollback().await.unwrap();
    let (admitted, waited) = waiting.await.unwrap();

    assert!(
        waited >= Duration::from_millis(900),
        "it waited for the lock: {waited:?}"
    );
    assert!(!admitted, "the heartbeat ended while it waited");
}

#[tokio::test]
async fn a_refusal_between_the_notice_and_the_ack_counts_the_rows_waiting_then() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    assert!(offer(&runtime, 1, true).await);

    notice(&mut drain, generation).await.unwrap();
    assert!(!offer(&runtime, 1, true).await, "refused after the notice");
    ack(&mut drain, &counted_rows(&world).await, generation)
        .await
        .unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();

    let reported = outages(&mut drain).await;
    assert_eq!(reported.len(), 1);
    assert_eq!((reported[0].buffered, reported[0].refused), (1, 1));
}

/// The snapshot that the first refusal of shard 0 took: the records waiting then.
async fn first_refusal_backlog(world: &World) -> Option<i64> {
    sqlx::query_scalar("SELECT refused_backlog FROM messaging.audit_capacity WHERE shard = 0")
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_refusal_that_waited_for_the_shard_counts_the_record_it_waited_for() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let mut holder = runtime.begin().await.unwrap();
    assert!(
        holder
            .queue_audit_record(&record(1), Some(1))
            .await
            .unwrap()
    );

    let waiting = {
        let runtime = runtime.clone();
        tokio::spawn(async move { offer(&runtime, 1, true).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    holder.commit().await.unwrap();

    assert!(!waiting.await.unwrap(), "the one-record shard is full");
    assert_eq!(first_refusal_backlog(&world).await, Some(1));
}

#[tokio::test]
async fn a_refusal_open_across_a_report_is_reported_once_and_never_with_an_old_snapshot() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);
    let mut open = runtime.begin().await.unwrap();
    assert!(!open.queue_audit_record(&record(2), Some(1)).await.unwrap());

    ack(&mut drain, &counted_rows(&world).await, generation)
        .await
        .unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    open.commit().await.unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();

    let reported = outages(&mut drain).await;
    assert_eq!(reported.len(), 1, "one outage: {reported:?}");
    assert_eq!((reported[0].buffered, reported[0].refused), (1, 2));
}
