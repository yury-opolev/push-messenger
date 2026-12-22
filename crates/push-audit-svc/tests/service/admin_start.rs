//! The admin listener started as push-audit starts it, from its settings.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use push_audit_svc::admin::{self, Runtime};
use push_audit_svc::config::{Startup, from_lookup};
use push_audit_svc::lock_probe::Backend;
use push_audit_svc::status::sources::PgStatusSources;
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::common::memory;
use crate::world::World;

const TOKEN: &str = "an-operator-token-of-at-least-32-characters";
const SETTINGS: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "hot": {"backend": "none"},
    "sink": {"primary": {"type": "immutableBlob", "provider": "s3", "container": "trail",
    "keyRef": "trail-key"}}}"#;

/// An address that was free a moment ago.
fn free_address() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

fn config(
    world: &World,
    file: &std::path::Path,
    extra: &[(&str, String)],
) -> Box<push_audit_svc::config::ServiceConfig> {
    let mut values: BTreeMap<String, String> = BTreeMap::from([
        (
            "PUSH_AUDIT_CONFIG_FILE".into(),
            file.to_str().unwrap().into(),
        ),
        ("PUSH_AUDIT_PREVIEW".into(), "1".into()),
        (
            "PUSH_MESSAGING_DATABASE_URL".into(),
            world.drain_url.clone(),
        ),
        (
            "PUSH_AUDIT_ARCHIVE_URL".into(),
            "s3://archive-bucket/trail".into(),
        ),
        (
            "PUSH_AUDIT_STAGING_URL".into(),
            "s3://staging-bucket/trail".into(),
        ),
        ("PUSH_AUDIT_KEY_PROVIDER".into(), "local".into()),
        ("PUSH_AUDIT_KEY_FILE".into(), "/keys/trail".into()),
    ]);
    values.extend(
        extra
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone())),
    );
    match from_lookup(&|name| values.get(name).cloned()).unwrap() {
        Startup::Run(config) => config,
        Startup::Off => panic!("audit is on"),
    }
}

fn runtime(world: &World) -> Runtime {
    let connector = Connector::from_options(world.drain_options());
    let stores = memory().stores;
    Runtime {
        sources: Arc::new(PgStatusSources::live(
            &connector,
            &stores.locked,
            None,
            Backend::Azure,
        )),
        connector,
        stores,
        hot: None,
        backend: Backend::Azure,
        keys: None,
    }
}

async fn get(address: &str, bearer: &str) -> reqwest::Result<reqwest::Response> {
    reqwest::Client::new()
        .get(format!("http://{address}/v1/audit/status"))
        .bearer_auth(bearer)
        .send()
        .await
}

#[tokio::test]
async fn the_listener_answers_with_the_token_and_stops_with_the_service() {
    let world = World::new().await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), SETTINGS).unwrap();
    let address = free_address();
    let extra = [
        ("PUSH_AUDIT_ADMIN_TOKEN", TOKEN.to_string()),
        ("PUSH_AUDIT_ADMIN_ADDR", address.clone()),
    ];
    let shutdown = CancellationToken::new();

    admin::start(
        &config(&world, file.path(), &extra),
        runtime(&world),
        &shutdown,
    )
    .await
    .unwrap();
    let wrong = get(&address, "wrong").await.unwrap();
    let right = get(&address, TOKEN).await.unwrap();
    let status: serde_json::Value = right.json().await.unwrap();

    assert_eq!(wrong.status(), 401);
    assert_eq!(status["immutability"]["state"], "verified");
    assert_eq!(status["immutability"]["backend"], "azure");
    assert_eq!(status["hot"]["enabled"], false);
    shutdown.cancel();
    for _ in 0..50 {
        if get(&address, TOKEN).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the listener kept serving after shutdown");
}

#[tokio::test]
async fn without_a_token_or_entra_nothing_is_bound_and_a_taken_address_stops_the_start() {
    let world = World::new().await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), SETTINGS).unwrap();
    let shutdown = CancellationToken::new();
    let off = config(&world, file.path(), &[]);
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = [
        ("PUSH_AUDIT_ADMIN_TOKEN", TOKEN.to_string()),
        (
            "PUSH_AUDIT_ADMIN_ADDR",
            held.local_addr().unwrap().to_string(),
        ),
    ];

    let none = admin::start(&off, runtime(&world), &shutdown).await;
    let busy = admin::start(
        &config(&world, file.path(), &taken),
        runtime(&world),
        &shutdown,
    )
    .await;

    assert!(none.is_ok());
    assert!(busy.is_err());
}
