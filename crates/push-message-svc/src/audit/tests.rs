use std::io::Write;

use push_audit::CONFIG_FILE_VARIABLE;
use push_credentials::ReloadableSecret;
use push_domain::audit::AuditTx;
use push_domain::{InMemoryStore, NoopNotifier, Store, Tx};

use super::*;
use crate::attachments::LinkKeys;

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
fn fail_closed_and_attachment_bytes_are_accepted() {
    let fail_closed = accepted_with("onSinkFailure", r#""failClosed""#);
    assert!(
        load_json(&fail_closed, Some("1")).is_ok(),
        "the heartbeat honours it"
    );

    let bytes = ACCEPTED
        .replace(r#""content": "metadata""#, r#""content": "full""#)
        .replace(r#""attachments": "hash""#, r#""attachments": "bytes""#);
    let accepted = load_json(&bytes, Some("1")).unwrap();
    assert_eq!(
        accepted.config().attachments,
        push_audit::AttachmentMode::Bytes
    );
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
    let keys = LinkKeys::build(&"a".repeat(44), None).unwrap();
    let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(keys));
    settings.files.enabled = true;
    let core = messaging(store.clone(), NoopNotifier, &agents, Some(&settings)).unwrap();
    assert!(core.attachments_enabled());
    assert!(core.max_files_per_message() > 0);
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

/// The operator's limits between agents reach the core that serves the messages.
#[tokio::test]
async fn the_core_takes_the_limits_between_agents_of_the_configuration() {
    let agents = AgentsConfig {
        chat_limits: push_domain::AgentChatLimits {
            per_5_minutes: 1,
            per_hour: 0,
        },
        ..AgentsConfig::default()
    };
    let service = messaging(InMemoryStore::default(), NoopNotifier, &agents, None).unwrap();
    crate::agent_chats::tests::takes_one_message_in_5_minutes(&service).await;
    crate::agent_chats::tests::takes_more_between_sessions(&service).await;
}
