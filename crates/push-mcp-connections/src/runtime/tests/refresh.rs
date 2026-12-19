use super::*;

#[cfg(windows)]
#[tokio::test]
async fn native_dpapi_restart_restores_refresh_scopes_and_mcp_tools() {
    let server = server().await;
    let name = format!("dpapi-{}-{}", std::process::id(), now());
    let store = Arc::new(store::SyntheticStore::new(format!("v2/{name}")));
    let mut config = config(&server.fake);
    config.name = name.clone();
    config.resource = crate::Resource::Omit;
    let first = Manager::start(
        vec![config.clone()],
        store.clone(),
        Arc::new(TestBrowser::default()),
    )
    .await
    .unwrap();
    first.action(&name, Action::SignIn).await.unwrap();
    first.shutdown();
    server
        .fake
        .require_refresh_scope
        .store(true, Ordering::SeqCst);
    let resumed = Manager::start(vec![config], store, Arc::new(TestBrowser::default()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while resumed.statuses()[0].state != State::Ready {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let connection = &resumed.connections[&name];
    let epoch = lock(&connection.session).epoch.clone();
    let session = Arc::new(AdapterSession::default());
    for request in [
        initialize(1),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    ] {
        let (sender, mut receiver) = mpsc::channel(16);
        resumed
            .forward(connection, &epoch, session.clone(), &request, &sender)
            .await
            .unwrap();
        let response = receiver.recv().await.unwrap();
        assert!(response.get("result").is_some(), "{response}");
    }
    let forms = lock(&server.fake.token_forms);
    let refresh = forms
        .iter()
        .find(|form| form["grant_type"] == "refresh_token")
        .unwrap();
    assert_eq!(
        refresh.get("scope").map(String::as_str),
        Some("read offline_access")
    );
    assert!(!refresh.contains_key("resource"));
    resumed.shutdown();
}

#[tokio::test]
async fn refresh_scope_does_not_add_unrequested_scopes() {
    for configured in [vec!["read".to_owned()], Vec::new()] {
        let server = server().await;
        let mut config = config(&server.fake);
        config.scopes = configured.clone();
        let manager = Manager::start(
            vec![config],
            Arc::new(MemoryStore::default()),
            Arc::new(TestBrowser::default()),
        )
        .await
        .unwrap();
        manager.action("notes", Action::SignIn).await.unwrap();
        lock(&manager.connections["notes"].session)
            .tokens
            .as_mut()
            .unwrap()
            .scopes = configured.clone();
        manager.action("notes", Action::Refresh).await.unwrap();
        let forms = lock(&server.fake.token_forms);
        let refresh = forms
            .iter()
            .find(|form| form["grant_type"] == "refresh_token")
            .unwrap();
        let expected = (!configured.is_empty()).then(|| configured.join(" "));
        assert_eq!(refresh.get("scope"), expected.as_ref());
        manager.shutdown();
    }
}

#[tokio::test]
async fn refresh_scope_uses_saved_or_configured_scopes_and_keeps_offline_access() {
    for saved in [
        vec!["read"],
        vec!["read", "offline_access"],
        vec![],
        vec!["read", "read", "offline_access"],
    ] {
        let server = server().await;
        let manager = manager(&server.fake, Arc::new(MemoryStore::default())).await;
        manager.action("notes", Action::SignIn).await.unwrap();
        {
            let mut session = lock(&manager.connections["notes"].session);
            session.tokens.as_mut().unwrap().scopes =
                saved.into_iter().map(str::to_owned).collect();
        }
        server
            .fake
            .require_refresh_scope
            .store(true, Ordering::SeqCst);
        manager.action("notes", Action::Refresh).await.unwrap();
        let forms = lock(&server.fake.token_forms);
        let refresh = forms
            .iter()
            .find(|form| form["grant_type"] == "refresh_token")
            .unwrap();
        assert_eq!(
            refresh.get("scope").map(String::as_str),
            Some("read offline_access")
        );
        manager.shutdown();
    }
}

#[tokio::test]
async fn resource_indicator_applies_to_authorize_token_refresh_and_binding() {
    let server = server().await;
    for resource in [
        None,
        Some(json!("api://example-app")),
        Some(json!(false)),
        Some(Value::Null),
    ] {
        let mut value = serde_json::to_value(config(&server.fake)).unwrap();
        if let Some(resource) = &resource {
            value["resource"] = resource.clone();
        }
        let cfg: ConnectionConfig = serde_json::from_value(value.clone()).unwrap();
        let store = Arc::new(MemoryStore::default());
        let manager = Manager::start(vec![cfg], store.clone(), Arc::new(TestBrowser::default()))
            .await
            .unwrap();
        manager.action("notes", Action::SignIn).await.unwrap();
        manager.action("notes", Action::Refresh).await.unwrap();
        let expected = match resource {
            None => Some(format!("{}/mcp", server.fake.base)),
            Some(Value::String(value)) => Some(value),
            _ => None,
        };
        let requests = std::mem::take(&mut *lock(&server.fake.resources));
        assert_eq!(
            requests,
            vec![expected.clone(), expected.clone(), expected.clone()],
            "authorize/token/refresh"
        );
        manager.shutdown();
        let resumed = Manager::start(
            vec![serde_json::from_value(value.clone()).unwrap()],
            store.clone(),
            Arc::new(TestBrowser::default()),
        )
        .await
        .unwrap();
        wait_state(&resumed, State::Ready).await;
        assert_eq!(
            std::mem::take(&mut *lock(&server.fake.resources)),
            vec![expected],
            "persisted resource on startup refresh"
        );
        resumed.shutdown();
        value["resource"] = json!("urn:different:resource");
        let changed = Manager::start(
            vec![serde_json::from_value(value).unwrap()],
            store.clone(),
            Arc::new(TestBrowser::default()),
        )
        .await
        .unwrap();
        wait_state(&changed, State::NeedsSignIn).await;
        assert!(
            lock(&server.fake.resources).is_empty(),
            "changed binding must not refresh"
        );
        changed.action("notes", Action::SignOut).await.unwrap();
        assert!(lock(&store.values).is_empty());
        changed.shutdown();
    }
}
