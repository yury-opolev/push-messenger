//! The `push-audit` binary and its run loop, with audit off, refused settings and no database.

use std::process::Command;

fn push_audit() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_push-audit"));
    for name in [
        "PUSH_AUDIT_CONFIG_FILE",
        "PUSH_AUDIT_PREVIEW",
        "PUSH_AUDIT_UNLOCKED_ARCHIVE",
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn with_audit_off_the_binary_exits_at_once_and_connects_to_nothing() {
    let output = push_audit()
        .env(
            "PUSH_MESSAGING_DATABASE_URL",
            "postgres://drain@127.0.0.1:1/push_messaging",
        )
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let logged = String::from_utf8_lossy(&output.stdout);
    assert!(logged.contains("nothing to do"), "{logged}");
}

const ENABLED: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "s3", "container": "trail",
    "keyRef": "trail-key"}}}"#;

#[test]
fn audit_on_without_the_preview_acknowledgement_stops_the_binary() {
    let settings = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(settings.path(), ENABLED).unwrap();

    let output = push_audit()
        .env("PUSH_AUDIT_CONFIG_FILE", settings.path())
        .output()
        .unwrap();

    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("PUSH_AUDIT_PREVIEW=1"), "{error}");
}

#[test]
fn an_archive_of_local_files_stops_the_binary_without_the_override() {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("audit.json");
    std::fs::write(&settings, ENABLED).unwrap();
    let key = directory.path().join("trail.key");
    std::fs::write(&key, [9; 32]).unwrap();
    let folder = |name: &str| {
        let path = directory.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        url::Url::from_directory_path(&path).unwrap().to_string()
    };

    let output = push_audit()
        .env("PUSH_AUDIT_CONFIG_FILE", &settings)
        .env("PUSH_AUDIT_PREVIEW", "1")
        .env(
            "PUSH_MESSAGING_DATABASE_URL",
            "postgres://drain@127.0.0.1:1/push_messaging",
        )
        .env(
            "PUSH_AUDIT_HOT_DATABASE_URL",
            "postgres://audit@127.0.0.1:1/push_audit",
        )
        .env("PUSH_AUDIT_ARCHIVE_URL", folder("archive"))
        .env("PUSH_AUDIT_STAGING_URL", folder("staging"))
        .env("PUSH_AUDIT_KEY_PROVIDER", "local")
        .env("PUSH_AUDIT_KEY_FILE", &key)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("cannot be locked"), "{error}");
}

#[tokio::test]
async fn run_with_audit_off_returns_without_connecting() {
    let shutdown = tokio_util::sync::CancellationToken::new();

    push_audit_svc::run(&|_| None, shutdown).await.unwrap();
}

#[tokio::test]
async fn an_unreachable_database_is_retried_until_shutdown() {
    let connector = push_store::Connector::from_url("postgres://drain@127.0.0.1:1/x").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = |name: &str| {
        let path = directory.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        let objects = object_store::local::LocalFileSystem::new_with_prefix(path).unwrap();
        push_audit_svc::sink::TrailStore::new(std::sync::Arc::new(objects))
    };
    let stores = push_audit_svc::archive::Stores {
        locked: store("archive"),
        staging: store("staging"),
        keys: std::sync::Arc::new(push_blob::keys::LocalKeyWrapper::from_keys([1; 32], None)),
    };
    let settings = push_audit_svc::Settings {
        interval: std::time::Duration::from_millis(20),
        ..push_audit_svc::Settings::default()
    };
    let shutdown = tokio_util::sync::CancellationToken::new();
    let stopper = shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        stopper.cancel();
    });

    let trail = push_audit_svc::Trail::of(&push_audit::AuditConfig::default());
    push_audit_svc::drain_until(&connector, &stores, &trail, settings, &shutdown).await;

    assert!(stores.staging.list("staging").await.unwrap().is_empty());
}
