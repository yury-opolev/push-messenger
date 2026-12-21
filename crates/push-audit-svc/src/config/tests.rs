use std::cell::RefCell;
use std::collections::BTreeMap;

use push_audit::CONFIG_FILE_VARIABLE;

use super::hot::{EXPORT_ROLE, WRITER_ROLE};
use super::*;
use crate::hot::schema::HotRoles;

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
            (
                HOT_DATABASE.url,
                "postgres://audit:secret@db/push_audit".to_string(),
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
        .without(HOT_DATABASE.url)
        .with(HOT_DATABASE.host, "db.example.test")
        .with(HOT_DATABASE.user, "push-audit")
        .read();

    let Ok(Startup::Run(config)) = entra else {
        panic!("{entra:?}");
    };
    assert!(config.azure.is_some());
    assert!(
        matches!(config.database, DatabaseTarget::Entra(ref database) if database.name == "push_messaging")
    );
    assert!(
        matches!(config.hot.target, Some(DatabaseTarget::Entra(ref database)) if database.name == "push_audit")
    );
}

/// `ENABLED` with the hot store's settings given as `hot`.
fn enabled_with_hot(hot: &str) -> String {
    ENABLED.replacen(
        "\"enabled\": true,",
        &format!("\"enabled\": true, \"hot\": {hot},"),
        1,
    )
}

#[test]
fn a_hot_store_of_postgres_needs_its_database_and_none_needs_nothing() {
    let missing = Environment::new(ENABLED).without(HOT_DATABASE.url).read();
    assert!(matches!(missing, Err(StartupError::Missing(name)) if name == HOT_DATABASE.url));

    let off = enabled_with_hot(r#"{"backend": "none"}"#);
    let Ok(Startup::Run(config)) = Environment::new(&off).without(HOT_DATABASE.url).read() else {
        panic!("a hot store that is off needs no database");
    };
    assert!(config.hot.target.is_none());
    assert_eq!(config.hot.roles, HotRoles::default());
}

#[test]
fn the_hot_database_must_not_be_the_messaging_database() {
    let same = Environment::new(ENABLED)
        .with(
            HOT_DATABASE.url,
            "postgres://audit:secret@db/push_messaging",
        )
        .read();

    assert!(matches!(same, Err(StartupError::Invalid { name, .. }) if name == HOT_DATABASE.name));
}

#[test]
fn a_legal_hold_needs_an_azure_archive() {
    let held = ENABLED.replacen(
        "\"deletedAccountDays\": 365",
        "\"deletedAccountDays\": 365, \"legalHold\": true",
        1,
    );

    let refused = Environment::new(&held).read();
    assert!(
        matches!(refused, Err(StartupError::Invalid { name, ref reason }) if name == ARCHIVE_URL && reason.contains("legal hold"))
    );
    let azure = Environment::new(&held)
        .with(
            ARCHIVE_URL,
            "https://trail.blob.core.windows.net/audit/days",
        )
        .with(
            STAGING_URL,
            "https://trail.blob.core.windows.net/audit/staging",
        )
        .read();
    assert!(matches!(azure, Ok(Startup::Run(_))), "{azure:?}");
}

#[test]
fn the_tables_backend_is_refused_until_it_exists() {
    let tables = enabled_with_hot(r#"{"backend": "tables", "tables": {"account": "audit"}}"#);

    let refused = Environment::new(&tables).read();

    assert!(
        matches!(refused, Err(StartupError::Invalid { name, ref reason }) if name == "audit.hot.backend" && reason.contains("not implemented"))
    );
}

#[test]
fn hot_roles_are_read_and_checked() {
    let renamed = Environment::new(ENABLED)
        .with(WRITER_ROLE, " writer_x ")
        .read();
    let Ok(Startup::Run(config)) = renamed else {
        panic!("{renamed:?}");
    };
    assert_eq!(config.hot.roles.writer, "writer_x");
    assert_eq!(config.hot.roles.export, "push_audit_export");

    let bad = Environment::new(ENABLED)
        .with(EXPORT_ROLE, "export\"; --")
        .read();
    assert!(matches!(bad, Err(StartupError::Invalid { name, .. }) if name == EXPORT_ROLE));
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

#[test]
fn the_metrics_listener_is_bound_only_with_an_address() {
    let address = |env: Environment| match env.read().unwrap() {
        Startup::Run(config) => config.metrics,
        Startup::Off => None,
    };

    let unset = address(Environment::new(ENABLED));
    let set = address(Environment::new(ENABLED).with(metrics::ADDR_VARIABLE, "0.0.0.0:9090"));

    assert_eq!(unset, None);
    assert_eq!(set, Some("0.0.0.0:9090".parse().unwrap()));
}

#[test]
fn a_metrics_address_that_is_not_an_address_is_refused() {
    let refused = Environment::new(ENABLED)
        .with(metrics::ADDR_VARIABLE, "nine thousand")
        .read();

    assert!(matches!(
        refused,
        Err(StartupError::Invalid {
            name: metrics::ADDR_VARIABLE,
            ..
        })
    ));
}
