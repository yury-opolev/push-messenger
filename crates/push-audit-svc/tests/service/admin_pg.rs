//! The admin actions against PostgreSQL: the access records an export and a status read queue,
//! the status read from the database, and the ledger that cannot be written.

use std::sync::Arc;

use chrono::Utc;
use push_audit::Exports;
use push_audit::record::trail::AccessAction;
use push_audit::record::{Body, Payload};
use push_audit::retention::Policy;
use push_audit::{AuditConfig, Segment, decode_line};
use push_audit_svc::access::{AccessLog, AdminActor, PgAccessLog};
use push_audit_svc::admin::{ActionError, AdminActions, ExportInput, TrailAdmin};
use push_audit_svc::archive::Archive;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::archive::read_ledger::ReadLedger;
use push_audit_svc::archive::staging;
use push_audit_svc::drain::Drain;
use push_audit_svc::export::plan::DayRange;
use push_audit_svc::hot::Hot;
use push_audit_svc::hot::query::ActorRole;
use push_audit_svc::sink::S3Options;
use push_audit_svc::status::sources::{PgStatusSources, SizeCache};
use push_audit_svc::status::{
    LockSeen, LockState, NotTracked, StatusSettings, StatusSources, collect,
};
use push_audit_svc::{Trail, cycle};
use push_store::Connector;
use serde_json::Value;
use uuid::Uuid;

use crate::common::{Memory, at, day, memory, resume};
use crate::sink_state::{locked_drain, pulse, trail};
use crate::world::{World, queue};

pub fn admin_actor() -> AdminActor {
    AdminActor {
        id: Uuid::from_u128(99),
        session: "entra:tenant".into(),
        client_ip: Some("192.0.2.9".into()),
    }
}

fn settings() -> StatusSettings {
    let config = AuditConfig::default();
    StatusSettings {
        config_version: config.version().to_string(),
        settings: config.redacted_settings(),
        quota_max_gb: config.quota.max_gb,
        hot_max_gb: None,
        hot_window_days: 3,
        lifecycle: Default::default(),
    }
}

/// The admin actions on a world whose access records go through `access`.
pub fn trail_admin(
    world: &World,
    memory: &Memory,
    target: &std::path::Path,
    access: Arc<dyn AccessLog>,
) -> TrailAdmin {
    let connector = Connector::from_options(world.drain_options());
    let lock = LockState::default();
    lock.set(LockSeen {
        verified: true,
        backend: "azure",
        at: push_audit::record::Timestamp(Utc::now()),
    });
    let sources = PgStatusSources {
        connector: connector.clone(),
        archive: memory.stores.locked.clone(),
        hot: Hot::none(),
        hot_enabled: false,
        shard: 0,
        lock,
        bridges: Arc::new(NotTracked),
        sizes: SizeCache::default(),
    };
    TrailAdmin {
        connector,
        stores: memory.stores.clone(),
        hot: Hot::none(),
        rehydrate: None,
        shard: 0,
        exports: Exports {
            allowed_targets: vec![target.to_str().unwrap().into()],
            expiry_days: 30,
            label: "Confidential".into(),
        },
        forbidden: Vec::new(),
        s3: S3Options::default(),
        access,
        status: settings(),
        sources: Arc::new(sources),
        permits: TrailAdmin::permits(),
        keys: None,
        eraser: None,
        retention: Policy::new(&AuditConfig::default().retention),
    }
}

pub fn pg_access(world: &World) -> Arc<dyn AccessLog> {
    let connector = Connector::from_options(world.drain_options());
    Arc::new(PgAccessLog::new(connector, trail().version))
}

/// Two records chained on 2026-12-20, then the days 2026-12-20 and 2026-12-21 finalized, with
/// the drain still holding its lock.
pub async fn finalized_days(world: &World, memory: &Memory) -> (Drain, Archive) {
    let (mut drain, generation) = locked_drain(world).await;
    let mut archive = resume(&memory.stores, &mut drain, "2026-12-20", generation).await;
    let mut owner = world.owner.acquire().await.unwrap();
    for subject in 1..=2 {
        queue(&mut owner, subject).await;
    }
    cycle(&mut drain, &mut archive, 10, at("2026-12-20T10:00:00Z"))
        .await
        .unwrap();
    cycle(&mut drain, &mut archive, 10, at("2026-12-22T00:00:01Z"))
        .await
        .unwrap();
    (drain, archive)
}

pub fn export_input(target: &std::path::Path) -> ExportInput {
    ExportInput {
        range: DayRange {
            from: day("2026-12-20"),
            to: day("2026-12-21"),
        },
        conversation: None,
        actor: Some((Uuid::from_u128(1), ActorRole::Author)),
        target: target.join("case-1").to_str().unwrap().into(),
    }
}

pub async fn access_rows(world: &World) -> Vec<Value> {
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload FROM messaging.audit_outbox WHERE kind = 'audit.access' ORDER BY id",
    )
    .fetch_all(&world.owner)
    .await
    .unwrap();
    payloads
        .iter()
        .map(|payload| serde_json::from_str(payload).unwrap())
        .collect()
}

#[tokio::test]
async fn an_export_writes_its_package_and_queues_an_access_record_that_the_drain_chains() {
    let world = World::new().await;
    let memory = memory();
    let (mut drain, mut archive) = finalized_days(&world, &memory).await;
    let directory = tempfile::tempdir().unwrap();
    let admin = trail_admin(&world, &memory, directory.path(), pg_access(&world));

    let done = admin
        .export(&admin_actor(), export_input(directory.path()))
        .await
        .unwrap();

    let folder = directory
        .path()
        .join("case-1")
        .join(done.finished.export_id.to_string());
    assert!(folder.join("package.json").exists());
    let records = std::fs::read_to_string(folder.join("records.jsonl")).unwrap();
    // Two records were chained; the filter selects the author of the first.
    assert_eq!(records.lines().count(), 1);
    assert!(folder.join("manifests/0/2026-12-20.json").exists());
    assert!(folder.join("manifests/0/2026-12-21.json").exists());
    assert!(done.finished.report.anchor.is_some());
    let rows = access_rows(&world).await;
    assert_eq!(rows.len(), 2, "an intent and a completing record");
    assert!(rows[0]["payload"].get("records").is_none());
    let row = &rows[1];
    assert_eq!(row["actor"]["kind"], "admin");
    assert_eq!(row["actor"]["id"], Uuid::from_u128(99).to_string());
    assert_eq!(row["actor"]["client_ip"], "192.0.2.9");
    assert_eq!(row["payload"]["action"], "export");
    assert_eq!(row["payload"]["records"], 1);
    assert_eq!(row["payload"]["filter"]["actor"]["mode"], "author");
    assert_eq!(row["payload"]["target"], done.target);

    let moved = cycle(&mut drain, &mut archive, 10, at("2026-12-22T00:00:02Z")).await;
    assert!(moved.unwrap() >= 1);
    let segment = Segment {
        day: day("2026-12-22"),
        shard: 0,
    };
    let mut accessed = 0;
    for part in staging::read(&memory.stores, segment).await.unwrap() {
        let text = staging::text(&memory.stores, segment, &part).await.unwrap();
        for line in text.lines() {
            let chained = decode_line(line).unwrap();
            if let Body::Plain(Payload::TrailAccessed(access)) = chained.record.body {
                assert_eq!(access.action, AccessAction::Export);
                accessed += 1;
            }
        }
    }
    assert_eq!(accessed, 2);
}

#[tokio::test]
async fn an_access_record_that_cannot_be_queued_leaves_no_package() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let directory = tempfile::tempdir().unwrap();
    let nowhere = Connector::from_url("postgres://nobody:none@127.0.0.1:1/none").unwrap();
    let access: Arc<dyn AccessLog> = Arc::new(PgAccessLog::new(nowhere, trail().version));
    let admin = trail_admin(&world, &memory, directory.path(), access);

    let failed = admin
        .export(&admin_actor(), export_input(directory.path()))
        .await;

    assert!(matches!(failed, Err(ActionError::Unavailable(_))));
    let package = directory.path().join("case-1");
    let left: Vec<_> = walk(&package);
    assert!(
        left.iter().all(|path| !path.ends_with("package.json")),
        "{left:?}"
    );
    assert!(left.is_empty(), "{left:?}");
    assert!(access_rows(&world).await.is_empty());
}

fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                walk(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[tokio::test]
async fn the_status_reads_the_database_and_is_recorded_as_an_access() {
    let world = World::new().await;
    let memory = memory();
    let (mut drain, generation) = locked_drain(&world).await;
    push_audit_svc::sink_state::beat(&mut drain, &trail(), pulse(generation))
        .await
        .unwrap();
    let runtime = crate::sink_state::runtime(&world);
    assert!(crate::sink_state::offer(&runtime, 10, true).await);
    let directory = tempfile::tempdir().unwrap();
    let admin = trail_admin(&world, &memory, directory.path(), pg_access(&world));

    let status = admin.status(&admin_actor()).await.unwrap();

    assert_eq!(status.sink.outbox_depth, 1);
    assert!(status.sink.healthy);
    assert!(status.sink.health.healthy_until.is_some());
    assert_eq!(status.immutability.state, "verified");
    assert_eq!(
        status.config_version,
        Trail::of(&AuditConfig::default()).version
    );
    let rows = access_rows(&world).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["payload"]["action"], "status");
    assert!(rows[0]["payload"].get("filter").is_none());
}

#[tokio::test]
async fn the_status_sees_an_expired_heartbeat_and_a_chain_that_has_not_started() {
    let world = World::new().await;
    let memory = memory();
    let connector = Connector::from_options(world.drain_options());
    let sources = PgStatusSources {
        connector,
        archive: memory.stores.locked.clone(),
        hot: Hot::none(),
        hot_enabled: false,
        shard: 0,
        lock: LockState::default(),
        bridges: Arc::new(NotTracked),
        sizes: SizeCache::default(),
    };

    let status = collect(&sources, &settings(), Utc::now()).await.unwrap();

    assert!(!status.sink.healthy);
    assert_eq!(status.sink.outbox_depth, 0);
    assert_eq!(status.archive.oldest_day, None);
    assert_eq!(status.immutability.state, "unverified");
    assert_eq!(sources.archive_bytes().await.unwrap(), 0);
}

#[tokio::test]
async fn the_read_only_ledger_reads_and_refuses_every_write() {
    let world = World::new().await;
    let memory = memory();
    let _held = finalized_days(&world, &memory).await;
    let mut ledger = ReadLedger::connect(&world.drain_options()).await.unwrap();

    let start = ledger.chain_start(0).await.unwrap().unwrap();
    let finalized = ledger
        .finalized_day(0, day("2026-12-20"))
        .await
        .unwrap()
        .unwrap();
    let latest = ledger.latest_day(0).await.unwrap().unwrap();
    let acked = ledger.acked_parts(0).await.unwrap();
    let writes = [
        ledger.start_chain(start, 1).await.map(drop),
        ledger.finalize(&finalized).await,
        ledger.acknowledge(&part(), 1).await,
    ];

    assert_eq!(start.day, day("2026-12-20"));
    assert_eq!(latest.day, day("2026-12-21"));
    assert!(acked.is_empty());
    for write in writes {
        assert!(
            matches!(write, Err(ArchiveError::Invalid(reason)) if reason == "read-only ledger")
        );
    }
    ledger.close().await.unwrap();
}

fn part() -> push_audit_svc::archive::ledger::PartAck {
    push_audit_svc::archive::ledger::PartAck {
        shard: 0,
        day: day("2026-12-20"),
        name: "part".into(),
        outbox: vec![1],
    }
}

#[tokio::test]
async fn the_status_reports_a_hot_store_that_is_on_even_when_it_cannot_answer() {
    let world = World::new().await;
    let memory = memory();
    memory
        .stores
        .locked
        .create("days/0/a", vec![0; 8])
        .await
        .unwrap();
    let nowhere = Connector::from_url("postgres://nobody:none@127.0.0.1:1/none").unwrap();
    let hots = [
        Hot::none(),
        Hot::postgres(&nowhere, &push_audit_svc::hot::schema::HotRoles::default()),
    ];

    for hot in hots {
        let sources = PgStatusSources {
            connector: Connector::from_options(world.drain_options()),
            archive: memory.stores.locked.clone(),
            hot,
            hot_enabled: true,
            shard: 0,
            lock: LockState::default(),
            bridges: Arc::new(NotTracked),
            sizes: SizeCache::default(),
        };

        let days = sources.hot_days().await.unwrap();

        assert_eq!(days, Some(Vec::new()));
        assert_eq!(sources.archive_bytes().await.unwrap(), 8);
        memory.stores.locked.delete("days/0/a").await.unwrap();
        assert_eq!(
            sources.archive_bytes().await.unwrap(),
            8,
            "the size is cached"
        );
        memory
            .stores
            .locked
            .create("days/0/a", vec![0; 8])
            .await
            .unwrap();
    }
}
