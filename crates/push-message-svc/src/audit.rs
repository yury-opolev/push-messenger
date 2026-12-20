//! The audit trail settings of message-svc (docs/audit-trail.md).
//!
//! The settings come from the mounted JSON file that `PUSH_AUDIT_CONFIG_FILE` names. They are
//! checked and logged once at startup. Without the variable, audit is off.

use push_audit::{AuditConfig, ConfigError};
use push_domain::audit::AuditSettings;
use push_domain::{Messaging, Notifier, Store, SystemClock};

use crate::config::AgentsConfig;
use crate::server::delta;

/// The messaging core with the agents' refusal delay, attachments when `attachments`, and the
/// audit settings from the environment.
pub(crate) fn messaging<S: Store, N: Notifier>(
    store: S,
    notifier: N,
    agents: &AgentsConfig,
    attachments: bool,
) -> Result<Messaging<S, SystemClock, N>, ConfigError> {
    let audit = load(|name| std::env::var(name).ok())?;
    Ok(Messaging::new(store, SystemClock, notifier)
        .with_refusal_delay(delta(agents.refusal_min), delta(agents.refusal_max))
        .with_attachments(attachments)
        .with_audit(audit))
}

/// Reads and checks the audit settings that `lookup` names, and logs them without secrets.
/// Settings the checks refuse stop the service.
pub(crate) fn load(lookup: impl Fn(&str) -> Option<String>) -> Result<AuditSettings, ConfigError> {
    let config = AuditConfig::from_lookup(lookup)?;
    let warnings = config.validate()?;
    tracing::info!(enabled = config.enabled, "{}", config.redacted());
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    Ok(AuditSettings::new(config))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use push_audit::CONFIG_FILE_VARIABLE;
    use push_domain::{InMemoryStore, NoopNotifier};

    use super::*;

    fn settings_file(json: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(json.as_bytes()).unwrap();
        file
    }

    fn load_file(file: &tempfile::NamedTempFile) -> Result<AuditSettings, ConfigError> {
        let path = file.path().to_str().unwrap().to_string();
        load(move |name| (name == CONFIG_FILE_VARIABLE).then(|| path.clone()))
    }

    #[test]
    fn without_the_variable_audit_is_off() {
        let settings = load(|_| None).unwrap();
        assert!(!settings.config().enabled);
    }

    #[test]
    fn the_mounted_file_sets_the_audit_settings() {
        let file = settings_file(
            r#"{"enabled": true, "content": "metadata",
                "attachments": "hash", "retention": {"days": 365, "deletedAccountDays": 365},
                "sink": {"primary": {"type": "immutableBlob", "provider": "azure",
                "container": "trail", "keyRef": "local:key"}}}"#,
        );
        let settings = load_file(&file).unwrap();
        assert!(settings.config().enabled);
        assert_eq!(settings.version(), settings.config().version().as_str());
    }

    #[test]
    fn refused_settings_stop_the_service() {
        let file = settings_file(r#"{"enabled": true}"#);
        assert!(matches!(load_file(&file), Err(ConfigError::Invalid(_))));
        let file = settings_file("{not json");
        assert!(matches!(load_file(&file), Err(ConfigError::Parse(_))));
    }

    #[test]
    fn the_core_records_nothing_without_audit_settings() {
        let core = messaging(
            InMemoryStore::new(),
            NoopNotifier,
            &AgentsConfig::default(),
            true,
        )
        .unwrap();
        assert!(core.attachments_enabled());
        assert!(!core.audit_enabled());
    }
}
