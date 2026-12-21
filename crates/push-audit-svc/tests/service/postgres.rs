//! The drain against PostgreSQL: the role's grants, commit-safe order, the single drainer,
//! the run loop and the binary.

use std::time::Duration;

use crate::common::{at, day, memory, record};
use push_audit::canonical_json;
use push_audit::record::Timestamp;
use push_audit_svc::archive::{Archive, Stores, staging};
use push_audit_svc::drain::Drain;
use push_audit_svc::{Settings, cycle, drain_until};
use push_store::Connector;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool};
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio_util::sync::CancellationToken;

struct World {
    _container: ContainerAsync<Postgres>,
    /// The database as its owner, to queue records as message-svc does.
    owner: PgPool,
    drain_url: String,
}

impl World {
    /// Postgres with `push_messaging`, migrated by `push-message-svc migrate`, which grants
    /// the drain role its access.
    async fn new() -> World {
        let container = Postgres::default()
            .with_tag("17-alpine")
            .start()
            .await
            .expect("start a Postgres container (is Docker running?)");
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let server = format!("127.0.0.1:{port}");
        let admin = PgPool::connect(&format!("postgres://postgres:postgres@{server}/postgres"))
            .await
            .unwrap();
        for statement in [
            "CREATE ROLE push_audit_drain LOGIN PASSWORD 'drain-secret'",
            "CREATE DATABASE push_messaging",
        ] {
            sqlx::query(statement).execute(&admin).await.unwrap();
        }
        admin.close().await;
        let owner_url = format!("postgres://postgres:postgres@{server}/push_messaging");
        let variables = [
            ("PUSH_DATABASE_URL", owner_url.clone()),
            ("PUSH_AUDIT_DRAIN_ROLE", "push_audit_drain".to_string()),
        ];
        let lookup = move |name: &str| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        let config = push_message_svc::MigrateConfig::from_lookup(lookup).unwrap();
        push_message_svc::migrate(config).await.unwrap();
        World {
            _container: container,
            owner: PgPool::connect(&owner_url).await.unwrap(),
            drain_url: format!("postgres://push_audit_drain:drain-secret@{server}/push_messaging"),
        }
    }

    fn drain_options(&self) -> PgConnectOptions {
        self.drain_url.parse().unwrap()
    }

    async fn drain(&self) -> Drain {
        Drain::connect(&self.drain_options()).await.unwrap()
    }

    async fn outbox(&self) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM messaging.audit_outbox ORDER BY id")
            .fetch_all(&self.owner)
            .await
            .unwrap()
    }
}

/// Queues a record as message-svc does, and returns its row id.
async fn queue(connection: &mut PgConnection, subject: u128) -> i64 {
    let record = record(subject);
    let payload = canonical_json(&serde_json::to_value(&record).unwrap()).unwrap();
    sqlx::query_scalar(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'opt_out.changed', $1, $2) RETURNING id",
    )
    .bind(payload)
    .bind(&record.config_version)
    .fetch_one(connection)
    .await
    .unwrap()
}

async fn ready_ids(drain: &mut Drain) -> Vec<i64> {
    let ready = drain.ready(100).await.unwrap();
    ready.iter().map(|queued| queued.id).collect()
}

#[tokio::test]
async fn the_drain_role_may_read_and_delete_the_outbox_and_nothing_else() {
    let world = World::new().await;
    let mut drain = PgConnection::connect(&world.drain_url).await.unwrap();

    let allowed = [
        "SELECT count(*) FROM messaging.audit_outbox",
        "DELETE FROM messaging.audit_outbox WHERE id < 0",
    ];
    for statement in allowed {
        sqlx::query(statement).execute(&mut drain).await.unwrap();
    }
    let denied = [
        "SELECT count(*) FROM messaging.conversation",
        "SELECT count(*) FROM messaging.audit_sink_state",
        "UPDATE messaging.audit_outbox SET kind = kind",
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'x', '{}', 'v')",
    ];
    for statement in denied {
        let refused = sqlx::query(statement)
            .execute(&mut drain)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("permission denied"),
            "{statement}: {refused}"
        );
    }
}

#[tokio::test]
async fn a_row_is_drained_only_once_no_running_transaction_can_precede_it() {
    let world = World::new().await;
    let mut drain = world.drain().await;
    let mut early = world.owner.begin().await.unwrap();
    let mut late = world.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *early)
        .await
        .unwrap();
    let first = queue(&mut late, 1).await;
    let second = queue(&mut early, 2).await;
    early.commit().await.unwrap();

    assert_eq!(
        ready_ids(&mut drain).await,
        [second],
        "the older transaction is final"
    );
    drain.remove(&[second]).await.unwrap();
    let mut open = world.owner.begin().await.unwrap();
    let third = queue(&mut open, 3).await;
    late.commit().await.unwrap();
    let mut after = world.owner.acquire().await.unwrap();
    let fourth = queue(&mut after, 4).await;

    assert_eq!(
        ready_ids(&mut drain).await,
        [first],
        "a row of a running transaction waits"
    );
    open.commit().await.unwrap();
    assert_eq!(ready_ids(&mut drain).await, [first, third, fourth]);
}

#[tokio::test]
async fn only_one_drainer_holds_the_lock_at_a_time() {
    let world = World::new().await;
    let mut first = world.drain().await;
    let mut second = world.drain().await;

    assert!(first.try_lock().await.unwrap());
    assert!(!second.try_lock().await.unwrap());
    first.close().await.unwrap();

    assert!(second.try_lock().await.unwrap());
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

/// Stages the queued rows now, as a crash after the put and before the delete leaves them.
async fn stage_without_removing(world: &World, stores: &Stores) {
    let mut drain = world.drain().await;
    let now = Timestamp(chrono::Utc::now());
    let reopened = Archive::open(stores.clone(), 0, now.day()).await.unwrap();
    let mut archive = reopened.archive;
    let queued = drain.ready(10).await.unwrap();
    archive.append(queued, now).await.unwrap();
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
    let settings = Settings {
        interval: Duration::from_millis(50),
        ..Settings::default()
    };

    let running = {
        let (stores, shutdown) = (memory.stores.clone(), shutdown.clone());
        tokio::spawn(async move { drain_until(&connector, &stores, settings, &shutdown).await })
    };
    for _ in 0..200 {
        if world.outbox().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
    assert_eq!(outbox, [vec![1, 2, 3], vec![4]], "each record chained once");
}

#[tokio::test]
async fn a_cycle_rolls_the_day_before_it_drains() {
    let world = World::new().await;
    let memory = memory();
    let mut drain = world.drain().await;
    let mut archive = Archive::open(memory.stores.clone(), 0, day("2026-12-20"))
        .await
        .unwrap()
        .archive;
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;

    assert_eq!(
        cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:01Z"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        cycle(&mut drain, &mut archive, 10, at("2026-12-21T00:00:02Z"))
            .await
            .unwrap(),
        0
    );

    assert_eq!(archive.day(), day("2026-12-21"));
    assert!(
        crate::common::manifest(&memory.stores, day("2026-12-20"))
            .await
            .is_some()
    );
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

#[tokio::test]
async fn the_binary_drains_into_sealed_file_stores_until_it_is_stopped() {
    let world = World::new().await;
    let directory = tempfile::tempdir().unwrap();
    let (archive, staging) = (
        directory.path().join("archive"),
        directory.path().join("staging"),
    );
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::create_dir_all(&staging).unwrap();
    let key = directory.path().join("trail.key");
    std::fs::write(&key, [9; 32]).unwrap();
    let settings = directory.path().join("audit.json");
    let enabled = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
        "sink": {"primary": {"type": "immutableBlob", "provider": "s3", "container": "trail",
        "keyRef": "trail-key"}}}"#;
    std::fs::write(&settings, enabled).unwrap();
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;

    let url = |path: &std::path::Path| url::Url::from_directory_path(path).unwrap().to_string();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_push-audit"))
        .env("PUSH_AUDIT_CONFIG_FILE", &settings)
        .env("PUSH_AUDIT_PREVIEW", "1")
        .env("PUSH_MESSAGING_DATABASE_URL", &world.drain_url)
        .env("PUSH_AUDIT_ARCHIVE_URL", url(&archive))
        .env("PUSH_AUDIT_STAGING_URL", url(&staging))
        .env("PUSH_AUDIT_KEY_PROVIDER", "local")
        .env("PUSH_AUDIT_KEY_FILE", &key)
        .spawn()
        .unwrap();
    for _ in 0..300 {
        if world.outbox().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(stop(&mut child), "push-audit stops cleanly");
    assert!(world.outbox().await.is_empty());
    let staged: Vec<_> = walk(&staging);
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
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test]
async fn serve_opens_the_stores_and_key_and_drains_until_shutdown() {
    let world = World::new().await;
    let directory = tempfile::tempdir().unwrap();
    let settings_file = directory.path().join("audit.json");
    std::fs::write(
        &settings_file,
        r#"{"enabled": false, "retention": {"days": 365,
        "deletedAccountDays": 365}, "sink": {"primary": {"type": "immutableBlob",
        "provider": "gcs", "container": "trail", "keyRef": "trail-key"}}}"#,
    )
    .unwrap();
    let key = directory.path().join("trail.key");
    std::fs::write(&key, [4; 32]).unwrap();
    let url = |name: &str| {
        let path = directory.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        url::Url::from_directory_path(path).unwrap().to_string()
    };
    let variables = std::collections::BTreeMap::from([
        (
            "PUSH_AUDIT_CONFIG_FILE",
            settings_file.to_str().unwrap().to_string(),
        ),
        ("PUSH_AUDIT_PREVIEW", "1".to_string()),
        ("PUSH_MESSAGING_DATABASE_URL", world.drain_url.clone()),
        ("PUSH_AUDIT_ARCHIVE_URL", url("archive")),
        ("PUSH_AUDIT_STAGING_URL", url("staging")),
        ("PUSH_AUDIT_KEY_PROVIDER", "local".to_string()),
        ("PUSH_AUDIT_KEY_FILE", key.to_str().unwrap().to_string()),
    ]);
    let lookup = |name: &str| variables.get(name).cloned();
    let Ok(push_audit_svc::Startup::Run(config)) = push_audit_svc::config::from_lookup(&lookup)
    else {
        panic!("a retained archive runs");
    };
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    let shutdown = CancellationToken::new();
    let stopper = shutdown.clone();
    let outbox = world.owner.clone();
    tokio::spawn(async move {
        for _ in 0..300 {
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.audit_outbox")
                .fetch_one(&outbox)
                .await
                .unwrap();
            if left == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stopper.cancel();
    });
    let settings = Settings {
        interval: Duration::from_millis(50),
        ..Settings::default()
    };

    push_audit_svc::serve(*config, &lookup, settings, shutdown)
        .await
        .unwrap();

    assert!(world.outbox().await.is_empty());
    assert_eq!(walk(&directory.path().join("staging")).len(), 1);
}
