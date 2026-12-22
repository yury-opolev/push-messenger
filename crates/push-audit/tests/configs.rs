//! The shared configuration fixture: the chart test reads the same cases.

use push_audit::{AuditConfig, CONFIG_FILE_VARIABLE};
use serde_json::{Map, Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/configs.json")).unwrap()
}

fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base), Value::Object(patch)) => {
            for (key, value) in patch {
                merge(base.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}

fn patched(case: &Value) -> String {
    if let Some(config) = case.get("config") {
        return config.to_string();
    }
    let mut config = fixture()["base"].clone();
    merge(&mut config, &case["patch"]);
    config.to_string()
}

fn base_with(patch: Value) -> AuditConfig {
    AuditConfig::from_json(&patched(&json!({ "patch": patch }))).unwrap()
}

fn cases(kind: &str) -> Vec<Value> {
    fixture()[kind].as_array().unwrap().clone()
}

#[test]
fn defaults_match_the_shared_fixture() {
    let defaults = serde_json::to_value(AuditConfig::default()).unwrap();
    assert_eq!(defaults, fixture()["defaults"]);
    assert_eq!(
        AuditConfig::from_json("{}").unwrap(),
        AuditConfig::default()
    );
}

#[test]
fn every_valid_case_passes_validation() {
    for case in cases("valid") {
        let config = AuditConfig::from_json(&patched(&case));
        let result = config.map(|config| config.validate());
        assert!(matches!(result, Ok(Ok(_))), "{}: {result:?}", case["name"]);
    }
}

#[test]
fn the_default_configuration_is_off_and_valid() {
    let config = AuditConfig::default();
    assert!(!config.enabled);
    assert_eq!(config.validate().unwrap(), Vec::<String>::new());
}

#[test]
fn every_invalid_case_is_refused_with_its_message() {
    for case in cases("invalid") {
        let expected = case["error"].as_str().unwrap();
        let error = match AuditConfig::from_json(&patched(&case)) {
            Ok(config) => config.validate().err().map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        let message = error.unwrap_or_else(|| panic!("{} was accepted", case["name"]));
        assert!(message.contains(expected), "{}: {message}", case["name"]);
    }
}

#[test]
fn validation_reports_every_problem_at_once() {
    let config = base_with(json!({ "hot": { "days": 0 }, "buffer": { "maxRecords": 0 } }));
    let message = config.validate().unwrap_err().to_string();
    assert!(message.contains("audit.hot.days must be"), "{message}");
    assert!(
        message.contains("audit.buffer.maxRecords must be"),
        "{message}"
    );
}

#[test]
fn a_shorter_deleted_account_retention_without_erasure_warns() {
    let config = base_with(json!({ "retention": { "deletedAccountDays": 90 } }));
    let warnings = config.validate().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].contains("audit.retention.deletedAccountDays"),
        "{warnings:?}"
    );
    let shredded =
        base_with(json!({ "retention": { "deletedAccountDays": 90 }, "erasure": "cryptoShred" }));
    assert_eq!(shredded.validate().unwrap(), Vec::<String>::new());
}

#[test]
fn a_backfill_while_audit_is_off_warns_that_it_does_nothing() {
    let off = base_with(json!({ "enabled": false, "backfill": true }));
    let warnings = off.validate().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("audit.backfill"), "{warnings:?}");
    let on = base_with(json!({ "backfill": true }));
    assert_eq!(on.validate().unwrap(), Vec::<String>::new());
}

#[test]
fn the_version_ignores_key_order_and_spelled_out_defaults() {
    let short = AuditConfig::from_json(r#"{"enabled":true,"scope":"agents"}"#).unwrap();
    let reordered =
        AuditConfig::from_json(r#"{"scope":"agents","content":"full","enabled":true}"#).unwrap();
    assert_eq!(short.version(), reordered.version());
    assert_eq!(short.version().to_string().len(), 64);
}

#[test]
fn the_version_changes_with_any_setting() {
    let base = base_with(json!({}));
    let longer = base_with(json!({ "retention": { "days": 366 } }));
    let relabelled = base_with(json!({ "exports": { "label": "Restricted" } }));
    assert_ne!(base.version(), longer.version());
    assert_ne!(base.version(), relabelled.version());
}

#[test]
fn the_version_is_pinned_for_the_default_configuration() {
    // SHA-256 of the fixture defaults as JSON with sorted keys and no spaces, computed outside Rust.
    let expected = "70069e10d1d026ee4d2a13929420b14f8bb4819ed31cc7aaa7ed28da9e0477bc";
    let version = AuditConfig::default().version();
    assert_eq!(version.to_string(), expected);
    assert_eq!(version.as_str(), expected);
}

#[test]
fn the_startup_line_shows_settings_but_no_key_or_endpoint_detail() {
    let config = base_with(json!({
        "sink": { "export": [ { "type": "webhook", "endpoint": "https://siem.example:8443/ingest/secret-path" } ] }
    }));
    let line = config.redacted().to_string();
    assert!(
        line.contains("\"enabled\":true") && line.contains("\"days\":365"),
        "{line}"
    );
    assert!(line.contains("https://siem.example:8443"), "{line}");
    assert!(
        !line.contains("audit-trail-key") && !line.contains("secret-path"),
        "{line}"
    );
    assert!(line.contains(&config.version().to_string()), "{line}");
}

#[test]
fn the_startup_line_keeps_an_endpoint_without_a_scheme_as_its_host() {
    let config = base_with(
        json!({ "sink": { "export": [ { "type": "syslog", "endpoint": "tls://syslog.example:6514" } ] } }),
    );
    assert!(
        config
            .redacted()
            .to_string()
            .contains("\"tls://syslog.example:6514\"")
    );
}

#[test]
fn without_a_config_file_audit_is_off() {
    let config = AuditConfig::from_lookup(|_| None).unwrap();
    assert_eq!(config, AuditConfig::default());
}

#[test]
fn the_config_file_variable_names_a_mounted_json_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("audit.json");
    std::fs::write(&path, patched(&json!({ "patch": {} }))).unwrap();
    let path = path.to_str().unwrap().to_string();
    let lookup = |name: &str| (name == CONFIG_FILE_VARIABLE).then(|| path.clone());
    let config = AuditConfig::from_lookup(lookup).unwrap();
    assert!(config.enabled);
    assert_eq!(config.retention.days, Some(365));
}

#[test]
fn an_unreadable_config_file_is_an_error_naming_the_variable() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory
        .path()
        .join("absent.json")
        .to_str()
        .unwrap()
        .to_string();
    let error = AuditConfig::from_lookup(|_| Some(missing.clone())).unwrap_err();
    assert!(error.to_string().contains(CONFIG_FILE_VARIABLE), "{error}");
}

#[test]
fn an_empty_config_file_variable_is_an_error() {
    let error = AuditConfig::from_lookup(|_| Some(String::new())).unwrap_err();
    assert!(error.to_string().contains(CONFIG_FILE_VARIABLE), "{error}");
}

#[test]
fn the_fixture_merge_keeps_null_keys() {
    let mut base = json!({ "a": { "b": 1 } });
    merge(&mut base, &json!({ "a": { "b": null, "c": 2 } }));
    let expected: Map<String, Value> =
        serde_json::from_value(json!({ "b": null, "c": 2 })).unwrap();
    assert_eq!(base["a"], Value::Object(expected));
}

fn with_exports(endpoints: &[&str]) -> AuditConfig {
    let export: Vec<Value> = endpoints
        .iter()
        .map(|endpoint| json!({ "type": "webhook", "endpoint": endpoint }))
        .collect();
    base_with(json!({ "sink": { "export": export } }))
}

const LEAKY_ENDPOINTS: [&str; 4] = [
    "https://siem.example:8443#fragment-secret",
    "https://siem.example?query-secret=1",
    "https://user-secret:pass-secret@siem.example/ingest",
    "siem.example:514#fragment-secret",
];

#[test]
fn the_startup_line_keeps_only_scheme_host_and_port_of_each_endpoint() {
    let line = with_exports(&LEAKY_ENDPOINTS).redacted().to_string();
    assert!(!line.contains("secret"), "{line}");
    assert!(line.contains("\"https://siem.example:8443\""), "{line}");
    assert!(line.contains("\"https://siem.example\""), "{line}");
    assert!(line.contains("\"siem.example:514\""), "{line}");
}

#[test]
fn the_startup_line_hides_an_endpoint_it_cannot_verify() {
    let line = with_exports(&["https://bad host-secret:1/x", "https://[::1]:4318/v1"])
        .redacted()
        .to_string();
    assert!(!line.contains("secret"), "{line}");
    assert!(line.contains("\"[redacted]\""), "{line}");
    assert!(line.contains("\"https://[::1]:4318\""), "{line}");
}

#[test]
fn debug_output_hides_the_key_reference_and_endpoint_details() {
    let config = with_exports(&LEAKY_ENDPOINTS);
    let debug = format!("{config:?} {:?}", config.sink);
    assert!(!debug.contains("secret"), "{debug}");
    assert!(!debug.contains("audit-trail-key"), "{debug}");
    assert!(debug.contains("audit-trail"), "{debug}");
}

#[test]
fn the_chart_payload_loads_as_the_same_settings() {
    let rendered: Map<String, Value> =
        serde_json::from_str(include_str!("fixtures/rendered.json")).unwrap();
    assert!(!rendered.is_empty());
    for case in cases("valid") {
        let name = case["name"].as_str().unwrap();
        let Some(payload) = rendered.get(name) else {
            continue;
        };
        let loaded = AuditConfig::from_json(payload.as_str().unwrap()).unwrap();
        let expected = AuditConfig::from_json(&patched(&case)).unwrap();
        assert_eq!(loaded, expected, "{name}");
        assert!(loaded.validate().is_ok(), "{name}");
    }
}

const SIGNED_TARGET: &str =
    "https://user-secret:pw-secret@audit.blob.example/exports?sig=secret#frag-secret";

#[test]
fn the_startup_line_and_debug_output_hide_export_target_secrets() {
    let config = base_with(
        json!({ "exports": { "allowedTargets": ["/var/push-audit-exports", SIGNED_TARGET] } }),
    );
    let line = config.redacted().to_string();
    let debug = format!("{config:?} {:?}", config.exports);
    for output in [&line, &debug] {
        assert!(!output.contains("secret"), "{output}");
        assert!(
            output.contains("https://audit.blob.example/exports"),
            "{output}"
        );
        assert!(output.contains("/var/push-audit-exports"), "{output}");
    }
}

#[test]
fn the_startup_line_and_debug_output_hide_a_postgres_connection_url() {
    let url = "postgres://audit:secret@db.example:5432/push_audit";
    let config = base_with(json!({ "hot": { "postgres": { "host": url } } }));
    let line = config.redacted().to_string();
    let debug = format!("{config:?}");
    for output in [&line, &debug] {
        assert!(!output.contains("secret"), "{output}");
        assert!(output.contains("[redacted]"), "{output}");
    }
    let plain = base_with(json!({ "hot": { "postgres": { "host": "db.example:5432" } } }));
    assert!(format!("{plain:?}").contains("db.example:5432"));
    assert!(plain.redacted().to_string().contains("\"db.example:5432\""));
}
