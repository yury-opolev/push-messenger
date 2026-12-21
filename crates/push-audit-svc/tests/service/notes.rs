//! The trail's own notes against PostgreSQL: the settings and an unverified archive.

use chrono::Utc;
use push_audit::AuditConfig;
use push_audit::record::{Body, Payload};
use push_audit_svc::Trail;
use push_audit_svc::trail::Unverified;
use push_audit_svc::trail_notes::{note_config, note_unverified};
use push_domain::audit::AuditSettings;
use push_domain::{Messaging, NoopNotifier, SystemClock};
use uuid::Uuid;

use crate::sink_state::{locked_drain, runtime, trail};
use crate::world::World;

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

/// A trail whose archive nothing proves locked, for the start `run`.
fn unverified(run: Uuid) -> Trail {
    Trail {
        unverified: Some(Unverified {
            backend: "file",
            run,
        }),
        ..trail()
    }
}

async fn unverified_rows(world: &World) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM messaging.audit_outbox WHERE kind = 'archive.unverified'",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_unverified_archive_is_recorded_once_for_each_start_under_the_lease() {
    let world = World::new().await;
    let (mut drain, generation) = locked_drain(&world).await;
    let (first, second) = (unverified(Uuid::new_v4()), unverified(Uuid::new_v4()));

    let verified = note_unverified(&mut drain, &trail(), generation)
        .await
        .unwrap();
    let noted = note_unverified(&mut drain, &first, generation)
        .await
        .unwrap();
    let again = note_unverified(&mut drain, &first, generation)
        .await
        .unwrap();
    let fenced = note_unverified(&mut drain, &second, generation - 1).await;
    let restarted = note_unverified(&mut drain, &second, generation)
        .await
        .unwrap();

    assert_eq!(
        (verified, noted, again, restarted),
        (false, true, false, true)
    );
    assert!(fenced.is_err());
    let records = drain.ready(10).await.unwrap();
    assert_eq!(records.len(), 2);
    let Body::Plain(Payload::ArchiveUnverified(recorded)) = &records[0].record.body else {
        panic!("{:?}", records[0].record);
    };
    assert_eq!(
        (recorded.backend.as_str(), recorded.reason.as_str()),
        ("file", "unlocked_override")
    );
}

#[tokio::test]
async fn sessions_that_fail_again_and_again_record_the_unverified_archive_once() {
    let world = World::new().await;
    sqlx::query(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'x', 'not a record', 'v')",
    )
    .execute(&world.owner)
    .await
    .unwrap();
    let memory = crate::common::memory();
    let connector = push_store::Connector::from_options(world.drain_options());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let settings = push_audit_svc::Settings {
        interval: std::time::Duration::from_millis(20),
        ..push_audit_svc::Settings::default()
    };
    let trail = unverified(Uuid::new_v4());
    let stopping = async {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        shutdown.cancel();
    };

    let draining =
        push_audit_svc::drain_until(&connector, &memory.stores, &trail, settings, &shutdown);
    tokio::join!(draining, stopping);

    assert_eq!(unverified_rows(&world).await, 1);
}
