use std::collections::BTreeMap;

use push_audit::CONFIG_FILE_VARIABLE;
use push_blob::keys::LocalKeyWrapper;

use super::*;
use crate::config::{
    ARCHIVE_URL, HOT_DATABASE, MESSAGING_DATABASE, PREVIEW_VARIABLE, STAGING_URL, Startup,
    from_lookup,
};

/// The settings of a running push-audit with `erasure` as given, and the file that holds them.
fn config(erasure: &str) -> (ServiceConfig, tempfile::NamedTempFile) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let json = format!(
        r#"{{"enabled": true, "erasure": "{erasure}",
        "retention": {{"days": 365, "deletedAccountDays": 365}},
        "sink": {{"primary": {{"type": "immutableBlob", "provider": "s3",
        "container": "trail", "keyRef": "trail-key"}}}}}}"#
    );
    std::fs::write(file.path(), json).unwrap();
    let values = BTreeMap::from([
        (
            CONFIG_FILE_VARIABLE,
            file.path().to_str().unwrap().to_string(),
        ),
        (PREVIEW_VARIABLE, "1".to_string()),
        (
            MESSAGING_DATABASE.url,
            "postgres://drain:x@db/push_messaging".to_string(),
        ),
        (
            HOT_DATABASE.url,
            "postgres://audit:x@db/push_audit".to_string(),
        ),
        (ARCHIVE_URL, "s3://archive-bucket/trail".to_string()),
        (STAGING_URL, "s3://staging-bucket/trail".to_string()),
        (crate::keys::PROVIDER, "local".to_string()),
        (crate::keys::FILE, "/keys/trail".to_string()),
    ]);
    let Startup::Run(config) = from_lookup(&|name| values.get(name).cloned()).unwrap() else {
        panic!("audit on must run");
    };
    (*config, file)
}

fn wrapper() -> Arc<dyn KeyWrapper> {
    Arc::new(LocalKeyWrapper::from_keys([1; 32], None))
}

#[tokio::test]
async fn keys_are_opened_only_with_crypto_shredding() {
    let (off, _file) = config("none");
    let (on, _held) = config("cryptoShred");
    let stop = CancellationToken::new();

    let without = open_keys(&off, wrapper(), None, &stop).await.unwrap();
    let with = open_keys(&on, wrapper(), None, &stop).await.unwrap();

    assert!(without.is_none());
    assert!(with.is_some());
}

#[tokio::test]
async fn crypto_shredding_without_a_hot_database_cannot_open_keys() {
    let (mut config, _file) = config("cryptoShred");
    config.hot.target = None;

    let refused = open_keys(&config, wrapper(), None, &CancellationToken::new()).await;

    assert!(refused.is_err());
}
