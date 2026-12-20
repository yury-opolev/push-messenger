use std::io::Write;

use push_audit::CONFIG_FILE_VARIABLE;
use push_domain::audit::AuditTx;
use push_domain::{InMemoryStore, NoopNotifier, Store, Tx};

use super::*;

/// Settings that the checks accept and message-svc can honour.
const ACCEPTED: &str = r#"{"enabled": true, "content": "metadata",
    "attachments": "hash", "retention": {"days": 365, "deletedAccountDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "azure",
    "container": "trail", "keyRef": "local:key"}}}"#;

fn settings_file(json: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(json.as_bytes()).unwrap();
    file
}

/// Loads `json` from a file, with `preview` as `PUSH_AUDIT_PREVIEW`.
fn load_json(json: &str, preview: Option<&str>) -> Result<AuditSettings, AuditStartupError> {
    let file = settings_file(json);
    let path = file.path().to_str().unwrap().to_string();
    let preview = preview.map(str::to_string);
    load(move |name| match name {
        CONFIG_FILE_VARIABLE => Some(path.clone()),
        PREVIEW_VARIABLE => preview.clone(),
        _ => None,
    })
}

/// `ACCEPTED` with `key` set to the JSON `value`.
fn accepted_with(key: &str, value: &str) -> String {
    ACCEPTED.replacen('{', &format!("{{\"{key}\": {value}, "), 1)
}

fn message(result: Result<AuditSettings, AuditStartupError>) -> String {
    result.expect_err("an error").to_string()
}

#[test]
fn without_the_variable_audit_is_off() {
    let settings = load(|_| None).unwrap();
    assert!(!settings.config().enabled);
}

#[test]
fn the_mounted_file_sets_the_audit_settings_in_a_preview() {
    let settings = load_json(ACCEPTED, Some("1")).unwrap();
    assert!(settings.config().enabled);
    assert_eq!(settings.version(), settings.config().version().as_str());
}

#[test]
fn audit_turned_on_needs_the_preview_acknowledgement() {
    for preview in [None, Some("0"), Some("yes")] {
        let error = load_json(ACCEPTED, preview).err();
        assert!(
            matches!(error, Some(AuditStartupError::Preview)),
            "{preview:?}"
        );
    }
    let off = load_json(r#"{"enabled": false}"#, None).unwrap();
    assert!(!off.config().enabled);
}

#[test]
fn settings_that_message_svc_cannot_honour_yet_are_refused() {
    let fail_closed = accepted_with("onSinkFailure", r#""failClosed""#);
    let error = message(load_json(&fail_closed, Some("1")));
    assert!(error.contains("audit.onSinkFailure failClosed"), "{error}");

    let bytes = ACCEPTED
        .replace(r#""content": "metadata""#, r#""content": "full""#)
        .replace(r#""attachments": "hash""#, r#""attachments": "bytes""#);
    let error = message(load_json(&bytes, Some("1")));
    assert!(error.contains("audit.attachments bytes"), "{error}");

    let without_attachments = accepted_with("include", r#"["messages"]"#)
        .replace(r#""content": "metadata""#, r#""content": "full""#)
        .replace(r#""attachments": "hash""#, r#""attachments": "bytes""#);
    assert!(load_json(&without_attachments, Some("1")).is_ok());
}

#[test]
fn refused_settings_stop_the_service() {
    let error = load_json(r#"{"enabled": true}"#, Some("1")).err();
    assert!(matches!(
        error,
        Some(AuditStartupError::Refused(ConfigError::Invalid(_)))
    ));
}

#[test]
fn a_startup_error_names_where_but_never_echoes_a_value() {
    let secret = "s3cret-value";
    let cases = [
        format!(r#"{{"scope": "{secret}"}}"#),
        format!(r#"{{"enabled": "{secret}"}}"#),
        format!(r#"{{"{secret}": true}}"#),
        format!(r#"{{"sink": {{"primary": {{"provider": "{secret}"}}}}}}"#),
        format!("{{{secret}"),
    ];
    for json in &cases {
        let error = message(load_json(json, None));
        assert!(!error.contains(secret), "{error}");
        assert!(error.contains("line 1 column"), "{error}");
    }
    let error = message(load_json(&cases[0], None));
    assert!(error.contains("at audit.scope at line 1"), "{error}");
}

#[tokio::test]
async fn the_core_records_nothing_without_audit_settings() {
    let store = InMemoryStore::new();
    let agents = AgentsConfig::default();
    let core = messaging(store.clone(), NoopNotifier, &agents, true).unwrap();
    assert!(core.attachments_enabled());
    assert!(!core.audit_enabled());
    tokio::task::yield_now().await;
    let mut tx = store.begin().await.unwrap();
    assert_eq!(
        tx.audit_run().await.unwrap(),
        None,
        "never on: nothing written"
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_start_with_audit_off_after_a_run_with_it_on_tells_once() {
    let store = InMemoryStore::new();
    let mut tx = store.begin().await.unwrap();
    tx.begin_audit_on(chrono::Utc::now()).await.unwrap();
    tx.commit().await.unwrap();
    messaging(store.clone(), NoopNotifier, &AgentsConfig::default(), false).unwrap();
    let mut last = Some(true);
    for _ in 0..100 {
        let mut tx = store.begin().await.unwrap();
        last = tx.audit_run().await.unwrap().map(|run| run.enabled);
        tx.rollback().await.unwrap();
        if last == Some(false) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        last,
        Some(false),
        "the reconciliation ran and wrote that audit is off"
    );
}
