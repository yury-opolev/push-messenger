//! The sink writer's state row against PostgreSQL: the heartbeat, the bound that message-svc's
//! runtime role checks, the outage records and the record of the settings.

use std::time::Duration;

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use push_audit::AuditConfig;
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit_svc::Trail;
use push_audit_svc::drain::Drain;
use push_audit_svc::sink_state::{Beat, beat, note_config};
use push_domain::Store;
use push_domain::audit::AuditTx;
use push_store::PgStore;
use sqlx::PgPool;

use crate::common::record;
use crate::world::World;

fn trail(bound: i64) -> Trail {
    let mut config = AuditConfig::default();
    config.buffer.max_records = bound;
    Trail::of(&config)
}

fn pulse(generation: i64, now: DateTime<Utc>, caught_up: bool) -> Beat {
    Beat {
        generation,
        now,
        healthy_for: Duration::from_secs(60),
        caught_up,
    }
}

/// Offers `count` records as message-svc's runtime role does, with `bound`. Returns how many
/// were queued.
async fn offer(runtime: &PgStore, count: u128, bound: i64) -> usize {
    let mut tx = runtime.begin().await.unwrap();
    let mut queued = 0;
    for subject in 0..count {
        if tx
            .queue_audit_record(&record(subject), bound)
            .await
            .unwrap()
        {
            queued += 1;
        }
    }
    push_domain::Tx::commit(tx).await.unwrap();
    queued
}

/// The records waiting in the outbox, read as the drain does.
async fn waiting(drain: &mut Drain) -> Vec<AuditRecord> {
    let ready = drain.ready(1000).await.unwrap();
    ready.into_iter().map(|queued| queued.record).collect()
}

async fn healthy(runtime: &PgStore, at: DateTime<Utc>) -> bool {
    let mut tx = runtime.begin().await.unwrap();
    let healthy = tx.audit_sink_healthy(at).await.unwrap();
    push_domain::Tx::rollback(tx).await.unwrap();
    healthy
}

async fn locked_drain(world: &World) -> (Drain, i64) {
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    (drain, generation)
}

/// Empties the outbox, as a drain that chained every row does.
async fn clear(owner: &PgPool) {
    sqlx::query("DELETE FROM messaging.audit_outbox")
        .execute(owner)
        .await
        .unwrap();
}

/// Now, to the microsecond that PostgreSQL and the records keep.
fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

#[tokio::test]
async fn the_runtime_role_counts_refusals_and_only_a_heartbeat_makes_the_sink_healthy() {
    let world = World::new().await;
    let runtime = PgStore::new(PgPool::connect_lazy(&world.runtime_url).unwrap());
    let (mut drain, generation) = locked_drain(&world).await;
    let now = now();

    assert_eq!(offer(&runtime, 5, 3).await, 3);
    assert!(!healthy(&runtime, now).await);
    beat(&mut drain, &trail(3), pulse(generation, now, false))
        .await
        .unwrap();

    assert!(healthy(&runtime, now + TimeDelta::seconds(59)).await);
    assert!(!healthy(&runtime, now + TimeDelta::seconds(61)).await);
    let refused: i64 = sqlx::query_scalar("SELECT refused FROM messaging.audit_sink_state")
        .fetch_one(&world.owner)
        .await
        .unwrap();
    assert_eq!(refused, 2);
    let mut connection = runtime.pool().acquire().await.unwrap();
    let forged = sqlx::query("UPDATE messaging.audit_sink_state SET healthy_until = now()")
        .execute(&mut *connection)
        .await;
    assert!(
        forged
            .unwrap_err()
            .to_string()
            .contains("permission denied")
    );
}

#[tokio::test]
async fn once_caught_up_the_drain_reports_refusals_and_the_outbox_takes_records_again() {
    let world = World::new().await;
    let runtime = PgStore::new(PgPool::connect_lazy(&world.runtime_url).unwrap());
    let (mut drain, generation) = locked_drain(&world).await;
    let started = now();
    assert_eq!(offer(&runtime, 4, 2).await, 2);
    clear(&world.owner).await;
    assert_eq!(offer(&runtime, 1, 2).await, 0, "the floor is not moved yet");

    beat(&mut drain, &trail(2), pulse(generation, started, false))
        .await
        .unwrap();
    assert!(waiting(&mut drain).await.is_empty(), "not caught up yet");
    let ended = started + TimeDelta::seconds(5);
    beat(&mut drain, &trail(2), pulse(generation, ended, true))
        .await
        .unwrap();

    let reported = waiting(&mut drain).await;
    assert_eq!(reported.len(), 1);
    let Body::Plain(Payload::SinkOutage(outage)) = &reported[0].body else {
        panic!("{reported:?}");
    };
    assert_eq!((outage.refused, outage.buffered), (3, 2));
    assert_eq!(outage.ended_at.unwrap().0, ended);
    assert_eq!(
        offer(&runtime, 1, 2).await,
        1,
        "room again after the report"
    );
}

#[tokio::test]
async fn a_stale_heartbeat_starts_an_outage_that_is_reported_with_the_rows_waiting() {
    let world = World::new().await;
    let runtime = PgStore::new(PgPool::connect_lazy(&world.runtime_url).unwrap());
    let (mut drain, generation) = locked_drain(&world).await;
    let first = now();
    beat(&mut drain, &trail(100), pulse(generation, first, true))
        .await
        .unwrap();
    offer(&runtime, 3, 100).await;

    let later = first + TimeDelta::minutes(5);
    beat(&mut drain, &trail(100), pulse(generation, later, false))
        .await
        .unwrap();
    clear(&world.owner).await;
    beat(&mut drain, &trail(100), pulse(generation, later, true))
        .await
        .unwrap();

    let reported = waiting(&mut drain).await;
    let Body::Plain(Payload::SinkOutage(outage)) = &reported[0].body else {
        panic!("{reported:?}");
    };
    assert_eq!(outage.started_at.0, first + TimeDelta::seconds(60));
    assert_eq!((outage.buffered, outage.refused), (3, 0));
    assert_eq!(reported[0].body.kind(), RecordKind::SinkOutage);
}

#[tokio::test]
async fn the_settings_are_recorded_once_for_each_version_and_only_under_the_lease() {
    let world = World::new().await;
    let (mut drain, generation) = locked_drain(&world).await;
    let now = now();
    let first = trail(10);
    let changed = trail(20);

    assert!(
        note_config(&mut drain, &first, generation, now)
            .await
            .unwrap()
    );
    assert!(
        !note_config(&mut drain, &first, generation, now)
            .await
            .unwrap()
    );
    assert!(
        note_config(&mut drain, &changed, generation, now)
            .await
            .unwrap()
    );
    let fenced = note_config(&mut drain, &first, generation - 1, now).await;

    assert!(fenced.is_err());
    let records = waiting(&mut drain).await;
    let applied: Vec<_> = records
        .iter()
        .map(|record| match &record.body {
            Body::Plain(Payload::ConfigApplied(applied)) => (
                record.config_version.clone(),
                applied.previous_version.clone(),
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        applied,
        [
            (first.version.clone(), None),
            (changed.version.clone(), Some(first.version.clone())),
        ]
    );
}
