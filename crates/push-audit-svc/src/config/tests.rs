use std::cell::RefCell;
use std::collections::BTreeMap;

use push_audit::CONFIG_FILE_VARIABLE;

use super::*;

const ENABLED: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "s3", "container": "trail",
    "keyRef": "trail-key"}}}"#;

/// A settings file and the variables of a push-audit that may run.
struct Environment {
    _file: tempfile::NamedTempFile,
    values: BTreeMap<&'static str, String>,
    asked: RefCell<Vec<String>>,
}

impl Environment {
    fn new(json: &str) -> Environment {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), json).unwrap();
        let values = BTreeMap::from([
            (
                CONFIG_FILE_VARIABLE,
                file.path().to_str().unwrap().to_string(),
            ),
            (PREVIEW_VARIABLE, "1".to_string()),
            (
                MESSAGING_DATABASE.url,
                "postgres://drain:secret@db/push_messaging".to_string(),
            ),
            (ARCHIVE_URL, "s3://archive-bucket/trail".to_string()),
            (STAGING_URL, "s3://staging-bucket/trail".to_string()),
            (crate::keys::PROVIDER, "local".to_string()),
            (crate::keys::FILE, "/keys/trail".to_string()),
        ]);
        Environment {
            _file: file,
            values,
            asked: RefCell::new(Vec::new()),
        }
    }

    fn without(mut self, name: &str) -> Environment {
        self.values.remove(name);
        self
    }

    fn with(mut self, name: &'static str, value: &str) -> Environment {
        self.values.insert(name, value.to_string());
        self
    }

    fn read(&self) -> Result<Startup, StartupError> {
        from_lookup(&|name| {
            self.asked.borrow_mut().push(name.to_string());
            self.values.get(name).cloned()
        })
    }
}

#[test]
fn with_audit_off_and_no_primary_sink_nothing_else_is_read() {
    let environment = Environment::new(r#"{"enabled": false}"#);

    assert!(matches!(environment.read(), Ok(Startup::Off)));
    assert_eq!(*environment.asked.borrow(), [CONFIG_FILE_VARIABLE]);
    let unset = Environment::new("{}").without(CONFIG_FILE_VARIABLE);
    assert!(matches!(unset.read(), Ok(Startup::Off)));
}

#[test]
fn audit_on_runs_with_every_setting_and_shows_no_url_or_key() {
    let Startup::Run(config) = Environment::new(ENABLED).read().unwrap() else {
        panic!("audit on must run");
    };

    assert!(config.audit.enabled);
    assert_eq!(config.archive_url, "s3://archive-bucket/trail");
    assert!(matches!(config.key, TrailKey::Local { .. }));
    assert!(config.azure.is_none());
    let shown = format!("{config:?}");
    for hidden in ["secret", "bucket", "/keys/trail"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
}

#[test]
fn a_primary_sink_kept_after_audit_is_off_still_runs() {
    let retained = ENABLED.replacen("true", "false", 1);

    assert!(matches!(
        Environment::new(&retained).read(),
        Ok(Startup::Run(_))
    ));
}

#[test]
fn audit_is_a_preview() {
    for preview in [None, Some("0"), Some("yes")] {
        let mut environment = Environment::new(ENABLED).without(PREVIEW_VARIABLE);
        if let Some(value) = preview {
            environment = environment.with(PREVIEW_VARIABLE, value);
        }
        assert!(matches!(environment.read(), Err(StartupError::Preview)));
    }
}

#[test]
fn settings_that_cannot_be_read_or_are_refused_stop_the_service_without_values() {
    let unreadable = Environment::new(r#"{"enabled": "secret-value"}"#)
        .read()
        .unwrap_err();
    assert!(matches!(unreadable, StartupError::Unreadable));
    assert!(!unreadable.to_string().contains("secret-value"));

    let refused = Environment::new(r#"{"enabled": true}"#).read();
    assert!(matches!(refused, Err(StartupError::Refused(_))));
}

#[test]
fn the_database_and_both_stores_are_required() {
    for name in [MESSAGING_DATABASE.url, ARCHIVE_URL, STAGING_URL] {
        let missing = Environment::new(ENABLED).without(name).read();
        assert!(matches!(missing, Err(StartupError::Missing(missing)) if missing == name));
    }
    let invalid = Environment::new(ENABLED)
        .with(MESSAGING_DATABASE.url, "mysql://db")
        .read();
    assert!(
        matches!(invalid, Err(StartupError::Invalid { name, .. }) if name == MESSAGING_DATABASE.url)
    );
    let unknown_mode = Environment::new(ENABLED)
        .with("PUSH_POSTGRES_AUTH", "kerberos")
        .read();
    assert!(matches!(unknown_mode, Err(StartupError::Invalid { .. })));
}

#[test]
fn staging_must_not_be_the_archive() {
    let same = Environment::new(ENABLED)
        .with(STAGING_URL, "s3://archive-bucket/trail/")
        .read()
        .unwrap_err();

    assert!(matches!(
        same,
        StartupError::Invalid {
            name: STAGING_URL,
            ..
        }
    ));
    assert!(same.to_string().contains("locked"), "{same}");
}

#[test]
fn entra_mode_reads_the_database_host_and_the_identity() {
    let entra = Environment::new(ENABLED)
        .without(MESSAGING_DATABASE.url)
        .with("PUSH_POSTGRES_AUTH", "azure-entra")
        .with(MESSAGING_DATABASE.host, "db.example.test")
        .with(MESSAGING_DATABASE.user, "push-audit-drain")
        .read();

    let Ok(Startup::Run(config)) = entra else {
        panic!("{entra:?}");
    };
    assert!(config.azure.is_some());
    assert!(
        matches!(config.database, DatabaseTarget::Entra(ref database) if database.name == "push_messaging")
    );
}

#[test]
fn the_lock_probe_runs_unless_the_development_override_skips_it() {
    let probed = |environment: Environment| match environment.read() {
        Ok(Startup::Run(config)) => Ok(config.probe_lock),
        Ok(Startup::Off) => panic!("audit on must run"),
        Err(error) => Err(error),
    };

    assert!(probed(Environment::new(ENABLED)).unwrap());
    assert!(probed(Environment::new(ENABLED).with(UNLOCKED_ARCHIVE, " ")).unwrap());
    assert!(!probed(Environment::new(ENABLED).with(UNLOCKED_ARCHIVE, "1")).unwrap());
    let invalid = probed(Environment::new(ENABLED).with(UNLOCKED_ARCHIVE, "yes"));
    assert!(matches!(
        invalid,
        Err(StartupError::Invalid {
            name: UNLOCKED_ARCHIVE,
            ..
        })
    ));
}
