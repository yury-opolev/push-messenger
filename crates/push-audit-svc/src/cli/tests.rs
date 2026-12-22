use std::time::Duration;

use push_audit::CONFIG_FILE_VARIABLE;

use super::*;

const AZURE: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "azure", "container": "trail",
    "keyRef": "trail-key"}}}"#;

const TABLES: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "hot": {"backend": "tables", "tables": {"account": "pushaudit", "auth": "key"}},
    "sink": {"primary": {"type": "immutableBlob", "provider": "s3", "container": "trail",
    "keyRef": "trail-key"}}}"#;

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

/// Runs `words` with the settings in `settings`, and returns what it printed.
async fn run_with(words: &[&str], settings: Option<&str>) -> anyhow::Result<String> {
    let file = tempfile::NamedTempFile::new().unwrap();
    if let Some(settings) = settings {
        std::fs::write(file.path(), settings).unwrap();
    }
    let path = file.path().to_str().unwrap().to_string();
    let lookup = |name: &str| match name {
        CONFIG_FILE_VARIABLE if settings.is_some() => Some(path.clone()),
        "PUSH_AUDIT_ARCHIVE_URL" => Some("https://account.blob.core.windows.net/trail".into()),
        _ => None,
    };
    let mut out = Vec::new();
    execute(&args(words), &lookup, &mut out, CancellationToken::new()).await?;
    Ok(String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn the_lifecycle_policy_is_printed_as_json() {
    let printed = run_with(&["lifecycle-policy"], Some(AZURE)).await.unwrap();

    let policy: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert!(policy["rules"].is_array(), "{printed}");
}

#[tokio::test]
async fn migrating_a_hot_store_in_tables_has_no_database_to_migrate() {
    let printed = run_with(&["migrate"], Some(TABLES)).await.unwrap();

    assert!(printed.is_empty());
}

#[tokio::test]
async fn the_ledger_command_refuses_what_it_does_not_know_and_audit_off() {
    let usage = run_with(&["ledger", "repair"], None).await.unwrap_err();
    let off = run_with(&["ledger", "rebuild"], None).await.unwrap_err();

    assert!(usage.to_string().contains("push-audit ledger rebuild"));
    assert!(off.to_string().contains("audit is off"));
}

#[tokio::test]
async fn without_a_command_the_service_runs_and_with_audit_off_stops_at_once() {
    assert!(run_with(&[], None).await.unwrap().is_empty());
}

#[tokio::test]
async fn waiting_for_a_signal_does_not_end_by_itself() {
    let waited = tokio::time::timeout(Duration::from_millis(50), terminated()).await;

    assert!(waited.is_err());
}

#[tokio::test]
async fn a_signal_cancels_the_shutdown() {
    let shutdown = CancellationToken::new();

    stop_when(&shutdown, std::future::ready(()));

    tokio::time::timeout(Duration::from_secs(5), shutdown.cancelled())
        .await
        .unwrap();
}
