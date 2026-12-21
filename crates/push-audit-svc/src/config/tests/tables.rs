use super::*;

fn tables(auth: &str) -> String {
    enabled_with_hot(&format!(
        r#"{{"backend": "tables", "tables": {{"account": "pushaudit", "auth": "{auth}"}}}}"#
    ))
}

fn with_workload(environment: Environment) -> Environment {
    environment
        .with("AZURE_CLIENT_ID", "client")
        .with("AZURE_TENANT_ID", "tenant")
        .with("AZURE_FEDERATED_TOKEN_FILE", "/var/run/token")
        .without(HOT_DATABASE.url)
}

fn tables_target(environment: &Environment) -> HotTarget {
    match environment.read() {
        Ok(Startup::Run(config)) => config.hot.target.expect("a hot target"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn tables_with_workload_identity_need_no_database_and_use_the_account_endpoint() {
    let environment = with_workload(Environment::new(&tables("workloadIdentity")));

    let HotTarget::Tables(target) = tables_target(&environment) else {
        panic!("expected the tables target");
    };
    assert_eq!(target.account, "pushaudit");
    assert_eq!(
        target.endpoint.as_str(),
        "https://pushaudit.table.core.windows.net/"
    );
    assert!(format!("{target:?}").contains("Entra"));
}

#[test]
fn tables_with_a_key_read_it_from_its_file_and_never_show_it() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "c2VjcmV0LWtleS1ieXRlcw==\n").unwrap();
    let environment = Environment::new(&tables("key"))
        .without(HOT_DATABASE.url)
        .with(hot_tables::KEY_FILE, file.path().to_str().unwrap());

    let HotTarget::Tables(target) = tables_target(&environment) else {
        panic!("expected the tables target");
    };
    let shown = format!("{target:?}");
    assert!(shown.contains("SharedKey"), "{shown}");
    assert!(!shown.contains("c2VjcmV0"), "{shown}");
}

#[test]
fn tables_with_a_key_need_the_key_file_and_refuse_one_that_is_not_a_key() {
    let missing = Environment::new(&tables("key")).read();
    assert!(matches!(missing, Err(StartupError::Missing(name)) if name == hot_tables::KEY_FILE));

    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "not base64 !").unwrap();
    let bad = Environment::new(&tables("key"))
        .with(hot_tables::KEY_FILE, file.path().to_str().unwrap())
        .read();
    assert!(matches!(bad, Err(StartupError::Invalid { name, .. }) if name == hot_tables::KEY_FILE));

    let absent = Environment::new(&tables("key"))
        .with(hot_tables::KEY_FILE, "/no/such/file")
        .read();
    assert!(
        matches!(absent, Err(StartupError::Invalid { name, .. }) if name == hot_tables::KEY_FILE)
    );
}

#[test]
fn tables_refuse_workload_identity_without_its_variables() {
    let refused = Environment::new(&tables("workloadIdentity"))
        .with("AZURE_CLIENT_ID", "client")
        .with("AZURE_FEDERATED_TOKEN_FILE", "/var/run/token")
        .read();

    assert!(
        matches!(refused, Err(StartupError::Invalid { .. })),
        "{refused:?}"
    );
}

#[test]
fn the_endpoint_is_https_or_loopback_and_carries_no_secret() {
    let environment = |endpoint: &str| {
        with_workload(Environment::new(&tables("workloadIdentity")))
            .with(hot_tables::ENDPOINT, endpoint)
    };
    for refused in [
        "http://tables.example.test",
        "https://user:pass@tables.example.test",
        "https://tables.example.test/?sig=1",
        "ftp://tables.example.test",
        "not a url",
    ] {
        let result = environment(refused).read();
        assert!(
            matches!(result, Err(StartupError::Invalid { name, .. }) if name == hot_tables::ENDPOINT),
            "{refused}"
        );
    }
    let HotTarget::Tables(target) = tables_target(&environment("http://127.0.0.1:10002/pushaudit"))
    else {
        panic!("expected the tables target");
    };
    assert_eq!(target.endpoint.as_str(), "http://127.0.0.1:10002/pushaudit");
}

#[test]
fn the_account_is_a_storage_account_name() {
    for bad in [
        "ab",
        "Upper",
        "has-dash",
        "waytoolongforastorageaccountname",
    ] {
        let hot = format!(
            r#"{{"backend": "tables", "tables": {{"account": "{bad}", "auth": "workloadIdentity"}}}}"#
        );
        let result = with_workload(Environment::new(&enabled_with_hot(&hot))).read();
        assert!(
            matches!(result, Err(StartupError::Invalid { .. })),
            "{bad}: {result:?}"
        );
    }
}

#[test]
fn crypto_shred_still_needs_the_postgres_hot_store() {
    let shred = tables("workloadIdentity").replacen(
        "\"enabled\": true,",
        "\"enabled\": true, \"erasure\": \"cryptoShred\",",
        1,
    );

    let result = with_workload(Environment::new(&shred)).read();

    assert!(
        matches!(result, Err(StartupError::Refused(_))),
        "{result:?}"
    );
}
