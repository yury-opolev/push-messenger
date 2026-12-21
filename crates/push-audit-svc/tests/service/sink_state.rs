//! The bound of the outbox and the sink writer's state against PostgreSQL: the capacity the
//! runtime role counts, the heartbeat, the outage episodes and the record of the settings.

use std::time::Duration;

use chrono::{DateTime, Utc};
use push_audit::AuditConfig;
use push_audit::record::trail::SinkOutage;
use push_audit::record::{AuditRecord, Body, Payload};
use push_audit_svc::Trail;
use push_audit_svc::drain::Drain;
use push_audit_svc::sink_state::{Beat, beat, note_config, note_unverified, notice};
use push_domain::audit::AuditSettings;
use push_domain::audit::AuditTx;
use push_domain::{Messaging, NoopNotifier, Store, SystemClock, Tx};
use push_store::PgStore;
use sqlx::PgPool;

use crate::common::record;
use crate::world::{World, ack};

fn trail() -> Trail {
    Trail::of(&AuditConfig::default())
}

fn pulse(generation: i64) -> Beat {
    Beat {
        generation,
        healthy_for: Duration::from_secs(60),
    }
}

fn runtime(world: &World) -> PgStore {
    PgStore::new(PgPool::connect_lazy(&world.runtime_url).unwrap())
}

/// Offers one counted record as message-svc's runtime role does, and commits or rolls back.
async fn offer(runtime: &PgStore, bound: i64, commit: bool) -> bool {
    let mut tx = runtime.begin().await.unwrap();
    let queued = tx
        .queue_audit_record(&record(1), Some(bound))
        .await
        .unwrap();
    if commit {
        tx.commit().await.unwrap();
    } else {
        tx.rollback().await.unwrap();
    }
    queued
}

/// The counted records, the refusals, and the counted rows in the outbox.
async fn counts(world: &World) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT sum(pending)::bigint FROM messaging.audit_capacity), \
         (SELECT sum(refused)::bigint FROM messaging.audit_refusal), \
         (SELECT count(*) FROM messaging.audit_outbox WHERE capacity_shard IS NOT NULL)",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap()
}

async fn locked_drain(world: &World) -> (Drain, i64) {
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    (drain, generation)
}

async fn outages(drain: &mut Drain) -> Vec<SinkOutage> {
    let ready: Vec<AuditRecord> = drain
        .ready(1000)
        .await
        .unwrap()
        .into_iter()
        .map(|queued| queued.record)
        .collect();
    ready
        .into_iter()
        .filter_map(|record| match record.body {
            Body::Plain(Payload::SinkOutage(outage)) => Some(outage),
            _ => None,
        })
        .collect()
}

/// The counted rows waiting, by id.
async fn counted_rows(world: &World) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT id FROM messaging.audit_outbox WHERE capacity_shard IS NOT NULL ORDER BY id",
    )
    .fetch_all(&world.owner)
    .await
    .unwrap()
}

/// The heartbeat, the refusals left to report and the open outage's start.
async fn state(world: &World) -> (Option<DateTime<Utc>>, i64, Option<DateTime<Utc>>) {
    sqlx::query_as("SELECT healthy_until, refused, outage_since FROM messaging.audit_sink_state")
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_exact_bound_holds_a_rollback_counts_nothing_and_only_a_heartbeat_admits() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;

    assert!(offer(&runtime, 1, false).await, "rolled back");
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, false).await, "a rolled back refusal");
    assert_eq!(counts(&world).await, (1, 1, 1));

    let mut tx = runtime.begin().await.unwrap();
    assert!(!tx.audit_sink_admits(2).await.unwrap(), "no heartbeat yet");
    tx.rollback().await.unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    let mut tx = runtime.begin().await.unwrap();
    assert!(tx.audit_sink_admits(32).await.unwrap());
    assert!(
        !tx.audit_sink_admits(1).await.unwrap(),
        "the outbox is full"
    );
    tx.rollback().await.unwrap();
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
async fn interleaved_producers_never_pass_the_bound_and_every_refusal_is_counted() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let mut producers = Vec::new();
    for _ in 0..40 {
        let runtime = runtime.clone();
        producers.push(tokio::spawn(async move {
            let mut tx = runtime.begin().await.unwrap();
            let queued = tx.queue_audit_record(&record(2), Some(8)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            tx.commit().await.unwrap();
            queued
        }));
    }
    let mut queued = 0;
    for producer in producers {
        queued += i64::from(producer.await.unwrap());
    }

    assert!((1..=8).contains(&queued), "{queued}");
    assert_eq!(counts(&world).await, (queued, 40 - queued, queued));
}

#[tokio::test]
async fn the_drain_frees_capacity_in_the_transaction_that_deletes_the_rows() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);

    let rows = counted_rows(&world).await;
    ack(&mut drain, &rows, generation).await.unwrap();
    ack(&mut drain, &rows, generation).await.unwrap();

    assert_eq!(counts(&world).await, (0, 1, 0), "freed once");
    assert!(offer(&runtime, 1, true).await, "room again");
}

#[tokio::test]
async fn an_outage_samples_the_backlog_first_and_closes_at_its_watermark_with_every_refusal() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    let expired: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE messaging.audit_sink_state SET healthy_until = now() - interval '5 minutes' \
         RETURNING healthy_until",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);

    notice(&mut drain, generation).await.unwrap();
    let backlog = counted_rows(&world).await;
    ack(&mut drain, &backlog, generation).await.unwrap();
    assert!(offer(&runtime, 1, true).await, "queued after the watermark");
    assert!(
        !offer(&runtime, 1, true).await,
        "refused during the open outage"
    );
    assert_eq!(state(&world).await.2, Some(expired));
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();

    let reported = outages(&mut drain).await;
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].started_at.0, expired);
    assert_eq!((reported[0].buffered, reported[0].refused), (1, 2));
    let (healthy_until, refused, open) = state(&world).await;
    assert!(healthy_until.is_some_and(|until| until > Utc::now()));
    assert_eq!((refused, open), (0, None));
    assert_eq!(counts(&world).await.1, 0);
}

#[tokio::test]
async fn refusals_alone_open_an_outage_that_alerts_until_the_backlog_drained() {
    let world = World::new().await;
    let runtime = runtime(&world);
    let (mut drain, generation) = locked_drain(&world).await;
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);

    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();
    let (_, alerted, open) = state(&world).await;
    assert_eq!(alerted, 1);
    assert!(open.is_some());
    assert!(
        outages(&mut drain).await.is_empty(),
        "the backlog still waits"
    );
    ack(&mut drain, &counted_rows(&world).await, generation)
        .await
        .unwrap();
    beat(&mut drain, &trail(), pulse(generation)).await.unwrap();

    let reported = outages(&mut drain).await;
    assert_eq!((reported[0].buffered, reported[0].refused), (1, 1));
    assert_eq!(Some(reported[0].started_at.0), open);
    assert_eq!(state(&world).await.1, 0);
}

/// Settings with audit on, told apart by their bound.
fn settings(bound: i64) -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    };
    config.retention.days = Some(30);
    config.buffer.max_records = bound;
    config
}

/// message-svc starting with `config`, as its runtime role.
async fn start_message_svc(world: &World, config: AuditConfig) {
    let messaging = Messaging::new(runtime(world), SystemClock, NoopNotifier)
        .with_audit(AuditSettings::new(config));
    messaging.register_audit_on().await.unwrap();
}

#[tokio::test]
async fn each_change_of_the_settings_is_recorded_once_whoever_starts_with_it() {
    let world = World::new().await;
    let (a, b, c) = (settings(10), settings(20), settings(30));

    start_message_svc(&world, a.clone()).await;
    start_message_svc(&world, a.clone()).await;
    start_message_svc(&world, b.clone()).await;
    let (mut drain, generation) = locked_drain(&world).await;
    let now = Utc::now();
    assert!(
        note_config(&mut drain, &Trail::of(&c), generation, now)
            .await
            .unwrap()
    );
    assert!(
        !note_config(&mut drain, &Trail::of(&c), generation, now)
            .await
            .unwrap()
    );
    let fenced = note_config(&mut drain, &Trail::of(&a), generation - 1, now).await;

    assert!(fenced.is_err());
    let records = drain.ready(1000).await.unwrap();
    let applied: Vec<_> = records
        .iter()
        .map(|queued| match &queued.record.body {
            Body::Plain(Payload::ConfigApplied(applied)) => (
                queued.record.config_version.clone(),
                applied.previous_version.clone(),
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    let version = |config: &AuditConfig| config.version().to_string();
    assert_eq!(
        applied,
        [
            (version(&a), None),
            (version(&b), Some(version(&a))),
            (version(&c), Some(version(&b))),
        ]
    );
}

#[tokio::test]
async fn an_unverified_archive_is_recorded_under_the_lease() {
    let world = World::new().await;
    let (mut drain, generation) = locked_drain(&world).await;
    let unverified = Trail {
        unverified: Some("file"),
        ..trail()
    };

    assert!(
        !note_unverified(&mut drain, &trail(), generation)
            .await
            .unwrap()
    );
    assert!(
        note_unverified(&mut drain, &unverified, generation)
            .await
            .unwrap()
    );
    let fenced = note_unverified(&mut drain, &unverified, generation - 1).await;

    assert!(fenced.is_err());
    let records = drain.ready(10).await.unwrap();
    assert_eq!(records.len(), 1);
    let Body::Plain(Payload::ArchiveUnverified(recorded)) = &records[0].record.body else {
        panic!("{:?}", records[0].record);
    };
    assert_eq!(
        (recorded.backend.as_str(), recorded.reason.as_str()),
        ("file", "unlocked_override")
    );
}
