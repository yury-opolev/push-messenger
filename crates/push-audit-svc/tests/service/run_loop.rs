//! The run loop against PostgreSQL: crash recovery, the day roll, a writer that lost its
//! lease mid-upload, `serve` and the binary.

use std::sync::Arc;
use std::time::Duration;

use push_audit::record::Timestamp;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::archive::recover::Recovery;
use push_audit_svc::archive::{Stores, staging};
use push_audit_svc::drain::Drain;
use push_audit_svc::sink::TrailStore;
use push_audit_svc::{Settings, Trail, cycle, drain_until};
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::common::{at, day, manifest, memory, names, resume};
use crate::faulty::Faulty;
use crate::world::{World, queue};

/// Stages the queued rows now, as a crash after the put and before the delete leaves them.
async fn stage_without_removing(world: &World, stores: &Stores) {
    let mut drain = world.drain().await;
    let generation = drain.try_lock().await.unwrap().unwrap();
    let now = Timestamp(chrono::Utc::now());
    let recovery = Recovery::find(stores.clone(), &mut drain, 0, generation)
        .await
        .unwrap();
    let mut archive = recovery.resume(&mut drain, now.day()).await.unwrap();
    let queued = drain.ready(10).await.unwrap();
    archive.append(queued, now).await.unwrap();
}

fn trail() -> Trail {
    Trail::of(&push_audit::AuditConfig::default())
}

fn quick() -> Settings {
    Settings {
        interval: Duration::from_millis(50),
        ..Settings::default()
    }
}

/// Takes the drainer's lock as soon as the last holder's session is gone.
async fn next_holder(world: &World) -> (Drain, i64) {
    for _ in 0..100 {
        let mut drain = world.drain().await;
        if let Some(generation) = drain.try_lock().await.unwrap() {
            return (drain, generation);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the drainer's lock was never released");
}

#[tokio::test]
async fn the_run_loop_removes_rows_a_crash_left_chained_and_drains_the_rest() {
    let world = World::new().await;
    let memory = memory();
    let mut owner = world.owner.acquire().await.unwrap();
    for subject in 1..=3 {
        queue(&mut owner, subject).await;
    }
    stage_without_removing(&world, &memory.stores).await;
    queue(&mut owner, 4).await;
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();

    let running = {
        let (stores, shutdown) = (memory.stores.clone(), shutdown.clone());
        tokio::spawn(
            async move { drain_until(&connector, &stores, &trail(), quick(), &shutdown).await },
        )
    };
    world.drained().await;
    shutdown.cancel();
    running.await.unwrap();

    assert!(world.outbox().await.is_empty());
    let today = Timestamp(chrono::Utc::now()).day();
    let segment = push_audit::Segment {
        day: today,
        shard: 0,
    };
    let parts = staging::read(&memory.stores, segment).await.unwrap();
    let outbox: Vec<Vec<i64>> = parts.into_iter().map(|part| part.outbox).collect();
    // Row 5 is the audit.config record that the session queued at its start.
    assert_eq!(
        outbox,
        [vec![1, 2, 3], vec![4, 5]],
        "each record chained once"
    );
}

#[tokio::test]
async fn an_unreadable_row_stalls_the_run_loop_and_stays_queued() {
    let world = World::new().await;
    let memory = memory();
    sqlx::query(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'x', 'not a record', 'v')",
    )
    .execute(&world.owner)
    .await
    .unwrap();
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();
    let stopper = shutdown.clone();

    let stopping = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stopper.cancel();
    };
    let trail = trail();
    tokio::join!(
        drain_until(&connector, &memory.stores, &trail, quick(), &shutdown),
        stopping
    );

    // The unreadable row, and the audit.config record queued behind it.
    assert_eq!(world.outbox().await.len(), 2);
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    let heartbeat: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT healthy_until FROM messaging.audit_sink_state")
            .fetch_one(&world.owner)
            .await
            .unwrap();
    assert_eq!(heartbeat, None, "a stalled drain renews no heartbeat");
}

#[tokio::test]
async fn a_cycle_rolls_the_day_before_it_drains_and_waits_for_a_clock_behind() {
    let world = World::new().await;
    let memory = memory();
    let (mut drain, generation) = next_holder(&world).await;
    let mut archive = resume(&memory.stores, &mut drain, "2026-12-20", generation).await;
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;

    let moved = cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:01Z")).await;
    assert_eq!(moved.unwrap(), 1);
    queue(&mut owner, 2).await;
    let behind = cycle(&mut drain, &mut archive, 10, at("2026-12-20T23:59:59Z")).await;
    assert_eq!(
        behind.unwrap(),
        0,
        "a clock behind the open day moves nothing"
    );

    assert_eq!(world.outbox().await.len(), 1);
    assert_eq!(archive.day(), day("2026-12-21"));
    assert!(
        manifest(&memory.stores, &mut drain, day("2026-12-20"))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_writer_that_lost_its_lease_mid_upload_leaves_only_a_stale_part() {
    let world = World::new().await;
    let memory = memory();
    let faulty = Arc::new(Faulty::over(memory.staging.clone()));
    let held = Stores {
        staging: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    queue(&mut owner, 2).await;
    let (mut old_drain, old) = next_holder(&world).await;
    let mut old_archive = resume(&held, &mut old_drain, "2026-12-20", old).await;
    let gate = faulty.hold_uploads();
    let lost = tokio::spawn(async move {
        let now = at("2026-12-20T10:00:00Z");
        cycle(&mut old_drain, &mut old_archive, 10, now).await
    });
    faulty.waiting.notified().await;
    world.terminate_drainers().await;

    let (mut drain, new) = next_holder(&world).await;
    let mut archive = resume(&memory.stores, &mut drain, "2026-12-20", new).await;
    let moved = cycle(&mut drain, &mut archive, 10, at("2026-12-20T10:00:05Z")).await;
    assert_eq!(moved.unwrap(), 2);
    cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:01Z"))
        .await
        .unwrap();
    gate.add_permits(1);
    assert!(
        lost.await.unwrap().is_err(),
        "the old writer cannot acknowledge"
    );
    let stale = names(&memory.stores.staging, "staging").await;
    assert_eq!(stale.len(), 1, "the old writer's upload landed late");

    let recovery = Recovery::find(memory.stores.clone(), &mut drain, 0, new)
        .await
        .unwrap();
    assert_eq!(recovery.stale(), stale);
    assert!(recovery.chained().is_empty());
    recovery
        .resume(&mut drain, day("2026-12-21"))
        .await
        .unwrap();
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    assert_eq!(
        manifest(&memory.stores, &mut drain, day("2026-12-20"))
            .await
            .unwrap()
            .records,
        2
    );
    assert!(world.outbox().await.is_empty());
}

#[tokio::test]
async fn an_upload_landing_after_recovery_is_reported_stale_and_never_archived() {
    let world = World::new().await;
    let memory = memory();
    let faulty = Arc::new(Faulty::over(memory.staging.clone()));
    let held = Stores {
        staging: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    queue(&mut owner, 2).await;
    let (mut old_drain, old) = next_holder(&world).await;
    let mut old_archive = resume(&held, &mut old_drain, "2026-12-20", old).await;
    let gate = faulty.hold_uploads();
    let lost = tokio::spawn(async move {
        let now = at("2026-12-20T10:00:00Z");
        cycle(&mut old_drain, &mut old_archive, 10, now).await
    });
    faulty.waiting.notified().await;
    world.terminate_drainers().await;

    let (mut drain, new) = next_holder(&world).await;
    let mut archive = resume(&memory.stores, &mut drain, "2026-12-20", new).await;
    gate.add_permits(1);
    assert!(lost.await.unwrap().is_err());
    assert_eq!(names(&memory.stores.staging, "staging").await.len(), 1);

    let moved = cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:01Z")).await;

    assert_eq!(moved.unwrap(), 2, "the rows go into the next day, once");
    assert_eq!(
        manifest(&memory.stores, &mut drain, day("2026-12-20"))
            .await
            .unwrap()
            .records,
        0
    );
    let staged = names(&memory.stores.staging, "staging").await;
    assert_eq!(staged.len(), 1);
    assert!(staged[0].contains("/2026-12-21/"), "{staged:?}");
    assert!(world.outbox().await.is_empty());
}

#[tokio::test]
async fn a_manifest_published_after_a_takeover_is_ignored_and_no_record_is_lost() {
    let world = World::new().await;
    let memory = memory();
    let faulty = Arc::new(Faulty::over(memory.locked.clone()));
    let held = Stores {
        locked: TrailStore::new(faulty.clone()),
        ..memory.stores.clone()
    };
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    queue(&mut owner, 2).await;
    let (mut former_drain, former) = next_holder(&world).await;
    let mut former_archive = resume(&held, &mut former_drain, "2026-12-20", former).await;
    let at_ten = at("2026-12-20T10:00:00Z");
    let moved = cycle(&mut former_drain, &mut former_archive, 10, at_ten).await;
    assert_eq!(moved.unwrap(), 2);
    let gate = faulty.hold_uploads_under("manifests/");
    let lost = tokio::spawn(async move {
        let midnight = at("2026-12-21T00:00:01Z");
        cycle(&mut former_drain, &mut former_archive, 10, midnight).await
    });
    faulty.waiting.notified().await;
    world.terminate_drainers().await;

    queue(&mut owner, 3).await;
    let (mut drain, new) = next_holder(&world).await;
    let mut archive = resume(&memory.stores, &mut drain, "2026-12-20", new).await;
    let late = cycle(&mut drain, &mut archive, 10, at("2026-12-20T23:59:59Z")).await;
    assert_eq!(
        late.unwrap(),
        1,
        "the new drainer chains and acknowledges the late record"
    );
    gate.add_permits(1);
    assert!(
        lost.await.unwrap().is_err(),
        "the former drainer cannot finalize"
    );
    cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:02Z"))
        .await
        .unwrap();

    let manifests = names(&memory.stores.locked, "manifests/0/2026-12-20").await;
    assert_eq!(
        manifests.len(),
        2,
        "both drainers published a manifest: {manifests:?}"
    );
    let recorded = drain
        .finalized_day(0, day("2026-12-20"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorded.generation, new);
    let counted = manifest(&memory.stores, &mut drain, day("2026-12-20"))
        .await
        .unwrap();
    assert_eq!(counted.records, 3, "no record is lost");
    let recovery = Recovery::find(memory.stores.clone(), &mut drain, 0, new)
        .await
        .unwrap();
    assert!(recovery.chained().is_empty() && recovery.stale().is_empty());
    assert!(names(&memory.stores.staging, "staging").await.is_empty());
    assert!(world.outbox().await.is_empty());
}

/// Asks the binary to stop as Kubernetes does. Windows has no SIGTERM, so it is killed.
fn stop(child: &mut std::process::Child) -> bool {
    if cfg!(unix) {
        let sent = std::process::Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        return sent.success() && child.wait().unwrap().success();
    }
    child.kill().unwrap();
    child.wait().is_ok()
}

/// A settings file, a key file and two store folders under `directory`.
struct Files {
    settings: std::path::PathBuf,
    key: std::path::PathBuf,
    archive: String,
    staging: std::path::PathBuf,
    staging_url: String,
}

fn files(directory: &std::path::Path, enabled: bool) -> Files {
    let settings = directory.join("audit.json");
    let text = format!(
        r#"{{"enabled": {enabled}, "retention": {{"days": 365, "deletedAccountDays": 365}},
        "sink": {{"primary": {{"type": "immutableBlob", "provider": "s3", "container": "trail",
        "keyRef": "trail-key"}}}}}}"#
    );
    std::fs::write(&settings, text).unwrap();
    let key = directory.join("trail.key");
    std::fs::write(&key, [9; 32]).unwrap();
    let folder = |name: &str| {
        let path = directory.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let url = url::Url::from_directory_path(&path).unwrap().to_string();
        (path, url)
    };
    let (_, archive) = folder("archive");
    let (staging, staging_url) = folder("staging");
    Files {
        settings,
        key,
        archive,
        staging,
        staging_url,
    }
}

#[tokio::test]
async fn the_binary_drains_into_sealed_file_stores_until_it_is_stopped() {
    let world = World::new().await;
    let directory = tempfile::tempdir().unwrap();
    let files = files(directory.path(), true);
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_push-audit"))
        .env("PUSH_AUDIT_CONFIG_FILE", &files.settings)
        .env("PUSH_AUDIT_PREVIEW", "1")
        .env("PUSH_MESSAGING_DATABASE_URL", &world.drain_url)
        .env("PUSH_AUDIT_ARCHIVE_URL", &files.archive)
        .env("PUSH_AUDIT_STAGING_URL", &files.staging_url)
        .env("PUSH_AUDIT_KEY_PROVIDER", "local")
        .env("PUSH_AUDIT_KEY_FILE", &files.key)
        .env("PUSH_AUDIT_UNLOCKED_ARCHIVE", "1")
        .spawn()
        .unwrap();
    world.drained().await;

    assert!(stop(&mut child), "push-audit stops cleanly");
    assert!(world.outbox().await.is_empty());
    let staged = walk(&files.staging);
    assert_eq!(staged.len(), 1, "{staged:?}");
    let sealed = std::fs::read(&staged[0]).unwrap();
    assert!(
        !sealed
            .windows(15)
            .any(|window| window == b"opt_out.changed")
    );
}

/// Every file under `directory`.
fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn serve_opens_the_stores_and_key_and_drains_until_shutdown() {
    let world = World::new().await;
    let directory = tempfile::tempdir().unwrap();
    let files = files(directory.path(), false);
    let variables = std::collections::BTreeMap::from([
        (
            "PUSH_AUDIT_CONFIG_FILE",
            files.settings.to_str().unwrap().to_string(),
        ),
        ("PUSH_AUDIT_PREVIEW", "1".to_string()),
        ("PUSH_MESSAGING_DATABASE_URL", world.drain_url.clone()),
        ("PUSH_AUDIT_ARCHIVE_URL", files.archive.clone()),
        ("PUSH_AUDIT_STAGING_URL", files.staging_url.clone()),
        ("PUSH_AUDIT_KEY_PROVIDER", "local".to_string()),
        (
            "PUSH_AUDIT_KEY_FILE",
            files.key.to_str().unwrap().to_string(),
        ),
        ("PUSH_AUDIT_UNLOCKED_ARCHIVE", "1".to_string()),
    ]);
    let lookup = |name: &str| variables.get(name).cloned();
    let Ok(push_audit_svc::Startup::Run(config)) = push_audit_svc::config::from_lookup(&lookup)
    else {
        panic!("a retained archive runs");
    };
    let config_version = config.audit.version().to_string();
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    let shutdown = CancellationToken::new();

    let serving = push_audit_svc::serve(*config, &lookup, quick(), shutdown.clone());
    let stopping = async {
        world.drained().await;
        shutdown.cancel();
    };
    let (served, ()) = tokio::join!(serving, stopping);

    served.unwrap();
    assert!(world.outbox().await.is_empty());
    assert_eq!(walk(&files.staging).len(), 1);
    let state: (Option<chrono::DateTime<chrono::Utc>>, Option<String>) = sqlx::query_as(
        "SELECT healthy_until, (SELECT version FROM messaging.audit_config_current) \
             FROM messaging.audit_sink_state",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert!(state.0.is_some_and(|until| until > chrono::Utc::now()));
    assert_eq!(state.1, Some(config_version));
}
