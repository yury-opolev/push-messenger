use super::*;
use axum::{
    Json, Router,
    body::Body,
    extract::{Form, Request, State as AxumState},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::AsyncWriteExt;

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

#[tokio::test]
async fn private_callback_slash_compatibility_and_actionable_rejections() {
    let server = server().await;
    for path in ["", "/"] {
        for provider_error in [false, true] {
            let mut cfg = config(&server.fake);
            cfg.redirect = Some(crate::Redirect::Scheme(format!(
                "com.push-messenger.test://auth{path}"
            )));
            let browser = Arc::new(TestBrowser::default());
            browser.hold.store(true, Ordering::SeqCst);
            let manager =
                Manager::start(vec![cfg], Arc::new(MemoryStore::default()), browser.clone())
                    .await
                    .unwrap();
            let endpoint = endpoint();
            manager.serve_endpoint(endpoint.clone()).await.unwrap();
            let no_pending = crate::relay_callback_to(
                &endpoint,
                "com.push-messenger.test://auth/?state=unused&code=secret",
            )
            .await
            .unwrap_err();
            assert!(no_pending.contains("No pending"), "{no_pending}");
            let m = manager.clone();
            let signing = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
            browser.gate.entered.notified().await;
            let auth = url::Url::parse(lock(&browser.opened).as_ref().unwrap()).unwrap();
            let params: HashMap<_, _> = auth.query_pairs().into_owned().collect();
            let state = &params["state"];
            {
                let mut session = lock(&manager.connections["notes"].session);
                session.pending.as_mut().unwrap().deadline =
                    tokio::time::Instant::now() - Duration::from_secs(1);
            }
            let expired = crate::relay_callback_to(
                &endpoint,
                &format!("com.push-messenger.test://auth/?state={state}&code=secret"),
            )
            .await
            .unwrap_err();
            assert!(
                expired.contains("expired") && !expired.contains("secret"),
                "{expired}"
            );
            {
                let mut session = lock(&manager.connections["notes"].session);
                session.pending.as_mut().unwrap().deadline =
                    tokio::time::Instant::now() + Duration::from_secs(180);
            }
            for (base, query, expected) in [
                (
                    "com.push-messenger.test://auth//",
                    format!("state={state}&code=secret"),
                    "redirect mismatch",
                ),
                (
                    "com.push-messenger.test://auth/x",
                    format!("state={state}&code=secret"),
                    "redirect mismatch",
                ),
                (
                    "com.push-messenger.test://other/",
                    format!("state={state}&code=secret"),
                    "redirect mismatch",
                ),
                (
                    "com.push-messenger.test://auth/",
                    "state=wrong&code=secret".into(),
                    "state mismatch",
                ),
                (
                    "com.push-messenger.test://auth/",
                    format!("state={state}&code=secret&iss=https%3A%2F%2Fwrong.example"),
                    "invalid parameters",
                ),
                (
                    "com.push-messenger.test://auth/",
                    format!("state={state}&code=secret&code=duplicate"),
                    "invalid parameters",
                ),
                (
                    "com.push-messenger.test://auth/",
                    format!("state={state}&code=secret&error=denied"),
                    "invalid parameters",
                ),
                (
                    "com.push-messenger.test://auth/",
                    format!(
                        "state={state}&code=secret{}",
                        "&extra=UNKNOWN_EXTENSION".repeat(31)
                    ),
                    "invalid parameters",
                ),
                (
                    "com.push-messenger.test://auth/",
                    format!("state={state}&code=secret&extra={}", "x".repeat(16 * 1024)),
                    "Invalid OAuth callback",
                ),
            ] {
                let error = crate::relay_callback_to(&endpoint, &format!("{base}?{query}"))
                    .await
                    .unwrap_err();
                assert!(error.contains(expected), "{error}");
                assert!(!error.contains("secret") && !error.contains(state));
            }
            let base = if path.is_empty() {
                "com.push-messenger.test://auth/"
            } else {
                "com.push-messenger.test://auth"
            };
            if provider_error {
                let error = crate::relay_callback_to(&endpoint, &format!("{base}?state={state}&error=invalid_target&error_description=Synthetic%20provider%20refusal&error_uri=https%3A%2F%2Fexample.test%2FUNKNOWN_EXTENSION&trace_id=UNKNOWN_EXTENSION&session_state=UNKNOWN_EXTENSION")).await.unwrap_err();
                assert!(
                    error.contains("Sign-in failed") && error.contains("tray"),
                    "{error}"
                );
                assert!(!error.contains("rejected"));
                assert!(
                    signing
                        .await
                        .unwrap()
                        .unwrap_err()
                        .contains("Synthetic provider refusal")
                );
                assert!(
                    manager.statuses()[0]
                        .error
                        .as_ref()
                        .unwrap()
                        .contains("Synthetic provider refusal")
                );
            } else {
                let response = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap()
                    .get(auth)
                    .send()
                    .await
                    .unwrap();
                let callback = response.headers()["location"].to_str().unwrap();
                let query = callback.split_once('?').unwrap().1;
                let mut callback = url::Url::parse(&format!("{base}?{query}")).unwrap();
                callback
                    .query_pairs_mut()
                    .append_pair("session_state", "UNKNOWN_EXTENSION");
                if path.is_empty() {
                    callback
                        .query_pairs_mut()
                        .append_pair("iss", &server.fake.base);
                }
                crate::relay_callback_to(&endpoint, callback.as_str())
                    .await
                    .unwrap();
                signing.await.unwrap().unwrap();
                assert_eq!(*lock(&server.fake.redirect), params["redirect_uri"]);
                assert_eq!(manager.statuses()[0].state, State::Ready);
                assert!(
                    crate::relay_callback_to(&endpoint, callback.as_str())
                        .await
                        .is_err()
                );
                assert!(
                    !serde_json::to_string(&*lock(&server.fake.token_forms))
                        .unwrap()
                        .contains("UNKNOWN_EXTENSION")
                );
            }
            assert!(
                !serde_json::to_string(&manager.statuses())
                    .unwrap()
                    .contains("UNKNOWN_EXTENSION")
            );
            assert!(
                !serde_json::to_string(&manager.link())
                    .unwrap()
                    .contains("UNKNOWN_EXTENSION")
            );
            manager.shutdown();
        }
    }
}

#[tokio::test]
async fn configured_loopbacks_redeem_with_exact_redirect_and_pkce() {
    let server = server().await;
    for (host, path) in [
        ("localhost", ""),
        ("127.0.0.1", "/auth"),
        ("::1", "/callback"),
    ] {
        let uri_host = if host == "::1" { "[::1]" } else { host };
        *lock(&server.fake.registered_redirect) = Some(format!("http://{uri_host}:{{port}}{path}"));
        let mut cfg = config(&server.fake);
        cfg.redirect = Some(crate::Redirect::Loopback(crate::LoopbackRedirect {
            host: host.into(),
            path: path.into(),
            port: 0,
        }));
        let manager = Manager::start(
            vec![cfg],
            Arc::new(MemoryStore::default()),
            Arc::new(TestBrowser::default()),
        )
        .await
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(3),
            manager.action("notes", Action::SignIn),
        )
        .await
        .unwrap()
        .unwrap();
        let redirect = lock(&server.fake.redirect).clone();
        let uri = url::Url::parse(&redirect).unwrap();
        assert_eq!(uri.host_str().unwrap().trim_matches(['[', ']']), host);
        assert!(redirect.ends_with(path));
        if path.is_empty() {
            assert!(!redirect.ends_with('/'));
        }
        assert_eq!(manager.statuses()[0].state, State::Ready);
        manager.shutdown();
    }
}

#[tokio::test]
async fn private_callback_uses_real_same_user_ipc_and_is_one_shot() {
    let server = server().await;
    server.fake.id_tokens.store(true, Ordering::SeqCst);
    let mut cfg = config(&server.fake);
    cfg.resource = crate::Resource::Omit;
    cfg.redirect = Some(crate::Redirect::Scheme(
        "com.push-messenger.test://auth/callback".into(),
    ));
    *lock(&server.fake.registered_redirect) = cfg.private_redirect().map(str::to_owned);
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let store = Arc::new(MemoryStore::default());
    let manager = Manager::start(vec![cfg], store.clone(), browser.clone())
        .await
        .unwrap();
    let endpoint = crate::revised_tests::endpoint();
    manager.serve_endpoint(endpoint.clone()).await.unwrap();
    let m = manager.clone();
    let sign_in = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
    browser.gate.entered.notified().await;
    let auth = lock(&browser.opened).clone().unwrap();
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(auth)
        .send()
        .await
        .unwrap();
    let mut callback = url::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("session_state", "UNKNOWN_EXTENSION")
        .append_pair("client_info", "UNKNOWN_EXTENSION")
        .append_pair("iss", &server.fake.base);
    let callback = callback.as_str();
    assert!(
        crate::relay_callback_to(&endpoint, &callback.replace("/callback?", "/wrong?"))
            .await
            .is_err()
    );
    assert!(
        crate::relay_callback_to(
            &endpoint,
            &callback.replace("/callback?", "/wrong/../callback?")
        )
        .await
        .is_err()
    );
    assert!(
        crate::relay_callback_to(&endpoint, &callback.replace("state=", "state=wrong"))
            .await
            .is_err()
    );
    crate::relay_callback_to(&endpoint, callback).await.unwrap();
    sign_in.await.unwrap().unwrap();
    assert_eq!(manager.statuses()[0].state, State::Ready);
    assert_eq!(
        manager.statuses()[0].account.as_deref(),
        Some("verified-account")
    );
    assert!(manager.statuses()[0].expires_at.is_some());
    for serialized in [
        serde_json::to_string(&manager.statuses()).unwrap(),
        serde_json::to_string(&manager.link()).unwrap(),
        serde_json::to_string(&*lock(&store.values)).unwrap(),
        serde_json::to_string(&*lock(&server.fake.token_forms)).unwrap(),
    ] {
        assert!(!serialized.contains("UNKNOWN_EXTENSION") && !serialized.contains("session_state"));
    }
    for id in 1..=2 {
        let (mut writer, mut reader) = ipc(&endpoint).await;
        adapter::write_message(&mut writer, &initialize(id))
            .await
            .unwrap();
        assert!(receive(&mut reader, id).await.get("result").is_some());
    }
    assert!(crate::relay_callback_to(&endpoint, callback).await.is_err());
    manager.shutdown();
}

#[tokio::test]
async fn private_callbacks_expire_cancel_signout_and_surface_provider_errors() {
    let server = server().await;
    for mode in [
        "cancel",
        "signout",
        "expired",
        "timeout",
        "error",
        "duplicate",
    ] {
        let mut cfg = config(&server.fake);
        cfg.redirect = Some(crate::Redirect::Scheme(
            "com.push-messenger.test://auth".into(),
        ));
        let browser = Arc::new(TestBrowser::default());
        browser.hold.store(true, Ordering::SeqCst);
        let store = Arc::new(MemoryStore::default());
        let manager = Manager::start(vec![cfg], store.clone(), browser.clone())
            .await
            .unwrap();
        let m = manager.clone();
        let signing = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
        browser.gate.entered.notified().await;
        let auth = url::Url::parse(lock(&browser.opened).as_ref().unwrap()).unwrap();
        let params: HashMap<_, _> = auth.query_pairs().into_owned().collect();
        let mut callback = url::Url::parse(&params["redirect_uri"]).unwrap();
        callback
            .query_pairs_mut()
            .append_pair("state", &params["state"]);
        if mode == "error" {
            callback
                .query_pairs_mut()
                .append_pair("error", "access_denied")
                .append_pair("error_description", "Synthetic refusal");
        } else {
            callback
                .query_pairs_mut()
                .append_pair("code", "CODE_MUST_NOT_LEAK");
        }
        match mode {
            "cancel" => manager.action("notes", Action::Cancel).await.unwrap(),
            "signout" => manager.action("notes", Action::SignOut).await.unwrap(),
            "expired" => {
                lock(&manager.connections["notes"].session)
                    .pending
                    .as_mut()
                    .unwrap()
                    .deadline = tokio::time::Instant::now() - Duration::from_secs(1)
            }
            "timeout" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(181)).await;
                tokio::task::yield_now().await;
                tokio::time::resume();
            }
            "duplicate" => {
                callback
                    .query_pairs_mut()
                    .append_pair("state", &params["state"]);
            }
            _ => {}
        }
        let accepted = manager.accept_callback(callback.as_str());
        assert_eq!(accepted, mode == "error", "{mode}");
        if mode == "expired" {
            assert_eq!(
                manager.callback_outcome(callback.as_str()),
                crate::CallbackOutcome::Expired
            );
        }
        if matches!(mode, "expired" | "duplicate") {
            manager.action("notes", Action::Cancel).await.unwrap();
        }
        let error = signing.await.unwrap().unwrap_err();
        assert!(!error.contains("CODE_MUST_NOT_LEAK"));
        assert!(!manager.accept_callback(callback.as_str()));
        assert!(
            lock(&manager.connections["notes"].session)
                .pending
                .is_none()
        );
        assert!(lock(&store.values).is_empty());
        if mode == "error" {
            assert!(
                manager.statuses()[0]
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("Synthetic refusal")
            );
        }
        assert!(
            !serde_json::to_string(&manager.link())
                .unwrap()
                .contains("CODE_MUST_NOT_LEAK")
        );
        manager.shutdown();
    }
}

#[tokio::test]
async fn late_startup_read_cannot_cancel_new_private_signin() {
    let server = server().await;
    let mut cfg = config(&server.fake);
    cfg.redirect = Some(crate::Redirect::Scheme(
        "com.push-messenger.test://auth".into(),
    ));
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let store = Arc::new(MemoryStore::default());
    store.read.arm();
    let manager = Manager::start(vec![cfg], store.clone(), browser.clone())
        .await
        .unwrap();
    let signing = manager.action("notes", Action::SignIn);
    tokio::pin!(signing);
    tokio::select! { biased;
        result = &mut signing => panic!("sign-in ended early: {result:?}"),
        _ = browser.gate.entered.notified() => {}
    }
    store.read.release.notify_one();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(manager.statuses()[0].state, State::SigningIn);
    assert!(
        lock(&manager.connections["notes"].session)
            .pending
            .is_some()
    );
    manager.action("notes", Action::Cancel).await.unwrap();
    assert!(signing.await.is_err());
    manager.shutdown();
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
#[ignore = "requires explicit TRAY_TEST_EXE; launches only a unique synthetic OS protocol handler"]
async fn native_os_protocol_launch_relays_callback_to_real_tray_ipc() {
    let tray = std::path::PathBuf::from(
        std::env::var_os("TRAY_TEST_EXE").expect("explicit tray executable required"),
    );
    let scheme = format!(
        "com.push-messenger.test.{}.{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(&scheme);
    assert!(!root.exists());
    let server = server().await;
    let mut cfg = config(&server.fake);
    cfg.redirect = Some(crate::Redirect::Scheme(format!("{scheme}://auth")));
    *lock(&server.fake.registered_redirect) = cfg.private_redirect().map(str::to_owned);
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let manager = Manager::start(vec![cfg], Arc::new(MemoryStore::default()), browser.clone())
        .await
        .unwrap();
    manager
        .serve_discovery()
        .await
        .expect("test requires unused tray connection endpoint");
    struct Cleanup {
        manager: Arc<Manager>,
        registrations: crate::protocol::Registrations,
        scheme: String,
        root: std::path::PathBuf,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.manager.shutdown();
            let _ = self.registrations.remove(&self.scheme);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    let cleanup = Cleanup {
        manager: manager.clone(),
        registrations: crate::protocol::Registrations::new(root.clone(), tray),
        scheme: scheme.clone(),
        root,
    };
    assert!(matches!(
        cleanup.registrations.ensure(&scheme, None).unwrap(),
        crate::protocol::Registration::Ready
    ));
    let m = manager.clone();
    let signing = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
    browser.gate.entered.notified().await;
    let auth = lock(&browser.opened).clone().unwrap();
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(auth)
        .send()
        .await
        .unwrap();
    let callback = response.headers()["location"]
        .to_str()
        .unwrap()
        .replace("://auth?", "://auth/?");
    let callback = format!("{callback}&session_state=UNKNOWN_EXTENSION");
    #[cfg(windows)]
    {
        #[allow(unsafe_code)]
        fn open_synthetic_uri(uri: &str) -> bool {
            let uri: Vec<u16> = uri.encode_utf16().chain([0]).collect();
            // SAFETY: The URI buffer is live and terminated. Null optional arguments
            // request the registered default verb, with no executable/shell arguments.
            unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    uri.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                ) as isize
                    > 32
            }
        }
        assert!(
            open_synthetic_uri(&callback),
            "Windows did not launch the synthetic handler"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let invalid = callback.replace("://auth/?", "://auth/wrong/..?");
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::process::Command::new("/usr/bin/open")
                .args(["-n", "-W", &invalid])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("invalid native callback process did not exit")
        .unwrap();
        assert!(
            output.status.success(),
            "macOS did not launch the synthetic handler"
        );
        assert!(
            lock(&manager.connections["notes"].session)
                .pending
                .is_some(),
            "native URL delivery must not normalize a mismatching callback path"
        );
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("/usr/bin/open")
                .arg(&callback)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("LaunchServices launch timed out")
        .unwrap();
        assert!(
            output.status.success(),
            "macOS did not launch the synthetic handler"
        );
    }
    let result = tokio::time::timeout(Duration::from_secs(20), signing)
        .await
        .expect("native OS did not deliver the synthetic protocol callback");
    result.unwrap().unwrap();
    assert_eq!(manager.statuses()[0].state, State::Ready);
    cleanup.registrations.remove(&scheme).unwrap();
}

#[tokio::test]
async fn private_signin_timeout_also_bounds_a_browser_opener_that_never_returns() {
    let server = server().await;
    let mut cfg = config(&server.fake);
    cfg.redirect = Some(crate::Redirect::Scheme(
        "com.push-messenger.test://auth/callback".into(),
    ));
    let browser = Arc::new(TestBrowser::default());
    browser.hang.store(true, Ordering::SeqCst);
    let store = Arc::new(MemoryStore::default());
    let manager = Manager::start(vec![cfg], store.clone(), browser.clone())
        .await
        .unwrap();
    let m = manager.clone();
    let signing = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
    browser.gate.entered.notified().await;
    assert!(
        lock(&manager.connections["notes"].session)
            .pending
            .is_some()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(181)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert!(
        signing.is_finished(),
        "browser dispatch must share the existing 180-second timeout"
    );
    assert!(signing.await.unwrap().is_err());
    assert_eq!(manager.statuses()[0].state, State::NeedsSignIn);
    assert!(
        lock(&manager.connections["notes"].session)
            .pending
            .is_none()
    );
    assert!(lock(&store.values).is_empty());
    manager.shutdown();
}

#[tokio::test]
async fn removing_connection_cancels_pending_and_disables_new_signin() {
    let server = server().await;
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let store = Arc::new(MemoryStore::default());
    let manager = Manager::start(vec![config(&server.fake)], store.clone(), browser.clone())
        .await
        .unwrap();
    let m = manager.clone();
    let signing = tokio::spawn(async move { m.action("notes", Action::SignIn).await });
    browser.gate.entered.notified().await;
    manager.remove("notes").await.unwrap();
    assert!(signing.await.unwrap().is_err());
    assert!(manager.statuses().is_empty());
    assert!(manager.action("notes", Action::SignIn).await.is_err());
    assert!(lock(&store.values).is_empty());
    manager.shutdown();
}

#[tokio::test]
async fn callback_relay_when_tray_absent_is_bounded_and_actionable() {
    let endpoint = endpoint();
    let error = crate::relay_callback_to(
        &endpoint,
        "com.push-messenger.test://auth?state=test&code=secret",
    )
    .await
    .unwrap_err();
    assert!(error.contains("Tray is not running"));
    assert!(!error.contains("secret"));
}

#[derive(Default)]
struct Gate {
    armed: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl Gate {
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
    async fn wait(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}
#[derive(Default)]
struct MemoryStore {
    values: Mutex<HashMap<String, String>>,
    read: Gate,
    write: Gate,
    broken: AtomicBool,
    write_error: Mutex<Option<&'static str>>,
    read_error: Mutex<Option<&'static str>>,
    cleanup_error: Mutex<Option<&'static str>>,
}
#[async_trait::async_trait]
impl TokenStore for MemoryStore {
    async fn cleanup(&self) -> Result<(), String> {
        lock(&self.cleanup_error).map_or(Ok(()), |error| Err(error.into()))
    }
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        let value = lock(&self.values).get(key).cloned();
        self.read.wait().await;
        if key == "v2/notes"
            && let Some(error) = *lock(&self.read_error)
        {
            return Err(error.into());
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err("unavailable".into());
        }
        Ok(value)
    }
    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.write.wait().await;
        if let Some(error) = *lock(&self.write_error) {
            return Err(error.into());
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err("unavailable".into());
        }
        lock(&self.values).insert(key.into(), value.into());
        Ok(())
    }
    async fn clear(&self, key: &str) -> Result<(), String> {
        if key == "v2/notes" {
            *lock(&self.read_error) = None;
        }
        lock(&self.values).remove(key);
        Ok(())
    }
}
#[derive(Default)]
struct TestBrowser {
    opened: Mutex<Option<String>>,
    hold: AtomicBool,
    hang: AtomicBool,
    bad_state: AtomicBool,
    gate: Gate,
}
#[async_trait::async_trait]
impl Browser for TestBrowser {
    async fn open(&self, url: &str) -> Result<(), String> {
        *lock(&self.opened) = Some(url.to_owned());
        self.gate.entered.notify_one();
        if self.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.hold.load(Ordering::SeqCst) {
            return Ok(());
        }
        let url = url.to_owned();
        let bad = self.bad_state.load(Ordering::SeqCst);
        tokio::spawn(async move {
            if bad {
                let url = url::Url::parse(&url).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                let _ = reqwest::Client::new()
                    .get(&query["redirect_uri"])
                    .query(&[("state", "incorrect"), ("code", "forged")])
                    .send()
                    .await;
            } else {
                let _ = reqwest::get(url).await;
            }
        });
        Ok(())
    }
}
#[derive(Clone, Default)]
struct Fake {
    base: String,
    resources: Arc<Mutex<Vec<Option<String>>>>,
    token_forms: Arc<Mutex<Vec<HashMap<String, String>>>>,
    registered_redirect: Arc<Mutex<Option<String>>>,
    refreshes: Arc<AtomicUsize>,
    refresh_padding: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
    bad_refresh: Arc<AtomicBool>,
    reject_always: Arc<AtomicBool>,
    oidc_only: Arc<AtomicBool>,
    sse: Arc<AtomicBool>,
    mixed_sse: Arc<AtomicBool>,
    get_events: Arc<AtomicBool>,
    close_events: Arc<AtomicBool>,
    get_ids: Arc<Mutex<Vec<String>>>,
    initialized: Arc<Mutex<BTreeSet<String>>>,
    incomplete_sse: Arc<AtomicBool>,
    require_negotiated_version: Arc<AtomicBool>,
    refresh_gate: Arc<Gate>,
    request_gate: Arc<Gate>,
    sessions: Arc<AtomicUsize>,
    challenge: Arc<Mutex<String>>,
    seen_sessions: Arc<Mutex<Vec<String>>>,
    nonce: Arc<Mutex<String>>,
    redirect: Arc<Mutex<String>>,
    id_tokens: Arc<AtomicBool>,
    bad_nonce: Arc<AtomicBool>,
    invalid_id: Arc<AtomicUsize>,
    pkce_metadata: Arc<AtomicUsize>,
    key: Option<Arc<ring::signature::Ed25519KeyPair>>,
}
struct Server {
    fake: Fake,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn server() -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pkcs8 =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let fake = Fake {
        base: format!("http://{}", listener.local_addr().unwrap()),
        key: Some(Arc::new(
            ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(),
        )),
        ..Default::default()
    };
    let routes=Router::new()
        .route("/mcp", get(protected).post(protected))
        .route("/metadata",get(|AxumState(f):AxumState<Fake>|async move{
            Json(json!({"resource":format!("{}/mcp",f.base),"authorization_servers":[f.base]}))
        }))
        .route("/.well-known/oauth-authorization-server",get(|AxumState(f):AxumState<Fake>|async move{
            if f.oidc_only.load(Ordering::SeqCst) { return StatusCode::NOT_FOUND.into_response(); }
            metadata(&f).into_response()
        }))
        .route("/.well-known/openid-configuration",get(|AxumState(f):AxumState<Fake>|async move{metadata(&f)}))
        .route("/authorize",get(|AxumState(f):AxumState<Fake>,axum::extract::Query(q):axum::extract::Query<HashMap<String,String>>|async move{
            lock(&f.resources).push(q.get("resource").cloned());
            assert_eq!(q["response_type"],"code"); assert_eq!(q["code_challenge_method"],"S256");
            if let Some(registered) = lock(&f.registered_redirect).as_ref() {
                let uri = url::Url::parse(&q["redirect_uri"]).unwrap();
                // {port} models only RFC 8252 any-port matching; everything else is exact.
                let registered = registered.replace("{port}", &uri.port_or_known_default().unwrap_or(0).to_string());
                assert_eq!(q["redirect_uri"], registered, "unregistered redirect_uri");
            }
            *lock(&f.challenge)=q["code_challenge"].clone();
            *lock(&f.nonce)=q["nonce"].clone();
            *lock(&f.redirect)=q["redirect_uri"].clone();
            let mut url=url::Url::parse(&q["redirect_uri"]).unwrap();
            url.query_pairs_mut().append_pair("state",&q["state"]).append_pair("code","test-code");
            axum::response::Redirect::to(url.as_str())
        }))
        .route("/token",post(|AxumState(f):AxumState<Fake>,Form(q):Form<HashMap<String,String>>|async move{
            lock(&f.token_forms).push(q.clone());
            lock(&f.resources).push(q.get("resource").cloned());
            if q["grant_type"]=="refresh_token" {
                f.refreshes.fetch_add(1,Ordering::SeqCst);
                f.refresh_gate.wait().await;
                if f.bad_refresh.load(Ordering::SeqCst) {
                    return (StatusCode::BAD_REQUEST,Json(json!({"error":"invalid_grant","error_description":"SECRET_MUST_NOT_LEAK"})));
                }
            } else {
                assert_eq!(q["code"],"test-code");
                assert_eq!(q["redirect_uri"], *lock(&f.redirect));
                use sha2::Digest; use base64::Engine;
                assert_eq!(*lock(&f.challenge),base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                    sha2::Sha256::digest(q["code_verifier"].as_bytes())));
            }
            let refresh_token = format!("REFRESH_SECRET{}", "x".repeat(f.refresh_padding.load(Ordering::SeqCst)));
            let mut response=json!({"access_token":"UPSTREAM_SECRET","refresh_token":refresh_token,
                "token_type":"Bearer","expires_in":3600,"scope":"read offline_access"});
            if f.id_tokens.load(Ordering::SeqCst) {
                use base64::Engine;
                let encode=|bytes:&[u8]|base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
                let header=encode(br#"{"alg":"EdDSA","kid":"fixture"}"#);
                let claims=encode(json!({"iss":f.base,"aud":"public-client","sub":"verified-subject",
                    "preferred_username":"verified-account","exp":if f.invalid_id.load(Ordering::SeqCst)==4 {1}else{now()+3600},"iat":now(),
                    "nonce":if f.bad_nonce.load(Ordering::SeqCst){"incorrect".into()}else{lock(&f.nonce).clone()}
                }).to_string().as_bytes());
                let mut claims:Value=serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
                if f.invalid_id.load(Ordering::SeqCst)==2 {claims["aud"]=json!("another-client");}
                if f.invalid_id.load(Ordering::SeqCst)==3 {claims["iss"]=json!("https://another-issuer.test");}
                let signed=format!("{header}.{}",encode(claims.to_string().as_bytes()));
                let signature=f.key.as_ref().unwrap().sign(signed.as_bytes());
                let mut signature=signature.as_ref().to_vec();
                if f.invalid_id.load(Ordering::SeqCst)==5 {signature[0]^=1;}
                response["id_token"]=json!(format!("{signed}.{}",encode(&signature)));
            }
            (StatusCode::OK,Json(response))
        }))
        .route("/jwks",get(|AxumState(f):AxumState<Fake>|async move{
            use base64::Engine;use ring::signature::KeyPair;
            Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","kid":"fixture","alg":"EdDSA","use":"sig",
                "x":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(f.key.as_ref().unwrap().public_key().as_ref())}]}))
        }))
        .route("/userinfo",get(||async{Json(json!({"sub":"synthetic-user","preferred_username":"test-account"}))}))
        .with_state(fake.clone());
    let task = tokio::spawn(async { axum::serve(listener, routes).await.unwrap() });
    Server { fake, task }
}
fn metadata(f: &Fake) -> Json<Value> {
    let mut value = json!({"issuer":f.base,"authorization_endpoint":format!("{}/authorize",f.base),
        "token_endpoint":format!("{}/token",f.base),"userinfo_endpoint":format!("{}/userinfo",f.base),
        "jwks_uri":format!("{}/jwks",f.base),"id_token_signing_alg_values_supported":["EdDSA"],
        "code_challenge_methods_supported":["S256"]});
    match f.pkce_metadata.load(Ordering::SeqCst) {
        1 => {
            value
                .as_object_mut()
                .unwrap()
                .remove("code_challenge_methods_supported");
        }
        2 => value["code_challenge_methods_supported"] = json!(["plain"]),
        _ => {}
    }
    Json(value)
}
async fn protected(AxumState(f): AxumState<Fake>, request: Request) -> Response {
    if request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        != Some("Bearer UPSTREAM_SECRET")
    {
        return Response::builder()
            .status(401)
            .header(
                "www-authenticate",
                format!("Bearer resource_metadata=\"{}/metadata\"", f.base),
            )
            .body(Body::empty())
            .unwrap();
    }
    if f.reject.swap(false, Ordering::SeqCst) || f.reject_always.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    f.request_gate.wait().await;
    if request.method() == axum::http::Method::GET {
        if !f.get_events.load(Ordering::SeqCst) {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let sid = request.headers()["mcp-session-id"].to_str().unwrap();
        if !lock(&f.initialized).contains(sid) {
            return StatusCode::CONFLICT.into_response();
        }
        let event = {
            let mut ids = lock(&f.get_ids);
            ids.push(
                request
                    .headers()
                    .get("last-event-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .into(),
            );
            ids.len()
        };
        let notification = json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{"session":sid}});
        let stream = futures_util::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from(
            format!("id: event-{event}\ndata: {notification}\n\n"),
        ))])
        .chain(futures_util::stream::poll_fn(move |cx| {
            if f.close_events.load(Ordering::SeqCst) {
                std::task::Poll::Ready(None)
            } else {
                let _ = cx;
                std::task::Poll::Pending
            }
        }));
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    let sid = request
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if let Some(sid) = &sid {
        lock(&f.seen_sessions).push(sid.clone());
    }
    let version = request.headers().get("mcp-protocol-version").cloned();
    let bytes = axum::body::to_bytes(request.into_body(), crate::MAX_MESSAGE)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    if f.require_negotiated_version.load(Ordering::SeqCst)
        && value["method"] != "initialize"
        && version.as_ref().and_then(|v| v.to_str().ok()) != Some("2025-06-18")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let id = value["id"].clone();
    if value.get("id").is_none() {
        if value["method"] == "notifications/initialized" {
            tokio::time::sleep(Duration::from_millis(5)).await;
            lock(&f.initialized).insert(sid.unwrap());
        }
        return StatusCode::ACCEPTED.into_response();
    }
    let init = value["method"] == "initialize";
    let sid =
        sid.unwrap_or_else(|| format!("session-{}", f.sessions.fetch_add(1, Ordering::SeqCst)));
    let response = if init {
        json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}})
    } else if value["method"] == "tools/list" {
        json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"fixture_echo","description":"Hermetic fixture","inputSchema":{"type":"object","properties":{}}}]}})
    } else {
        json!({"jsonrpc":"2.0","id":id,"result":{"session":sid,"echo":value["params"]}})
    };
    if f.incomplete_sse.load(Ordering::SeqCst) {
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
            ))
            .unwrap();
    }
    if f.sse.load(Ordering::SeqCst) {
        let mixed = f.mixed_sse.load(Ordering::SeqCst);
        let end = if mixed { "\n\n" } else { "\r\n\r\n" };
        let events = format!(
            ": keepalive\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\r\n\r\ndata: {response}{end}"
        );
        let stream = futures_util::stream::iter(
            events
                .as_bytes()
                .chunks(if mixed { events.len() } else { 11 })
                .map(|s| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(s)))
                .collect::<Vec<_>>(),
        )
        .chain(futures_util::stream::pending());
        Response::builder()
            .header("content-type", "text/event-stream")
            .header("mcp-session-id", sid)
            .body(Body::from_stream(stream))
            .unwrap()
    } else {
        let mut r = Json(response).into_response();
        r.headers_mut()
            .insert("mcp-session-id", sid.parse().unwrap());
        r
    }
}
fn config(f: &Fake) -> ConnectionConfig {
    ConnectionConfig {
        name: "notes".into(),
        url: format!("{}/mcp", f.base),
        client_id: "public-client".into(),
        scopes: vec!["read".into(), "offline_access".into()],
        authority: None,
        redirect_port: 0,
        redirect: None,
        resource: crate::Resource::Default,
    }
}
async fn manager(f: &Fake, store: Arc<MemoryStore>) -> Arc<Manager> {
    let m = Manager::start(vec![config(f)], store, Arc::new(TestBrowser::default()))
        .await
        .unwrap();
    wait_state(&m, State::NeedsSignIn).await;
    m
}
async fn wait_state(m: &Manager, state: State) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while m.statuses()[0].state != state {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn roundtrip(
    m: &Manager,
    session: Arc<AdapterSession>,
    message: Value,
) -> Result<Value, String> {
    let c = &m.connections["notes"];
    let epoch = lock(&c.session).epoch.clone();
    let (tx, mut rx) = mpsc::channel(16);
    let forwarding = m.forward(c, &epoch, session, &message, &tx);
    tokio::pin!(forwarding);
    loop {
        tokio::select! {
            biased;
            Some(value)=rx.recv()=>if value.get("id")==message.get("id") {return Ok(value)},
            result=&mut forwarding=>{result?;return rx.try_recv().map_err(|_|"no response".into());}
        }
    }
}
fn initialize(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
}
#[tokio::test]
async fn persistence_failure_keeps_specific_safe_reason_in_status() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    for error in [
        "credential exceeds encrypted file limit",
        "OS secure store write failed (Win32 error 8)",
        "credential name exceeds OS secure store limit",
    ] {
        *lock(&store.write_error) = Some(error);
        assert!(m.action("notes", Action::SignIn).await.is_err());
        assert_eq!(m.statuses()[0].state, State::NeedsSignIn);
        assert_eq!(m.statuses()[0].error.as_deref(), Some(error));
    }
    *lock(&store.write_error) = None;
    m.action("notes", Action::SignIn).await.unwrap();
    *lock(&store.write_error) = Some("encrypted credential file write failed");
    assert!(m.action("notes", Action::Refresh).await.is_err());
    assert_eq!(
        m.statuses()[0].error.as_deref(),
        Some("encrypted credential file write failed")
    );
    assert_eq!(m.statuses()[0].state, State::NeedsSignIn);
    for error in [
        "UPSTREAM_SECRET untrusted provider error",
        "OS secure store write failed (Win32 error UPSTREAM_SECRET)",
        "OS secure store write failed (Win32 error 8) UPSTREAM_SECRET",
        "OS secure store write failed (Win32 error 4294967296)",
    ] {
        *lock(&store.write_error) = Some(error);
        assert!(m.action("notes", Action::SignIn).await.is_err());
        assert_eq!(
            m.statuses()[0].error.as_deref(),
            Some("Connection action failed; check registration or sign in again")
        );
    }
    m.shutdown();
}

#[tokio::test]
async fn damaged_index_can_be_signed_out_removed_and_replaced_after_restart() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    for action in [Action::SignOut, Action::SignIn] {
        *lock(&store.read_error) = Some("invalid encrypted credential; sign in again");
        let m = manager(&s.fake, store.clone()).await;
        m.action("notes", action).await.unwrap();
        m.shutdown();
    }
    *lock(&store.read_error) = Some("invalid encrypted credential; sign in again");
    let m = manager(&s.fake, store).await;
    m.remove("notes").await.unwrap();
    assert!(m.statuses().is_empty());
    m.shutdown();
}

#[tokio::test]
async fn startup_cleanup_failure_is_visible_without_disabling_the_manager() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    *lock(&store.cleanup_error) = Some("unsafe encrypted credential directory");
    let m = Manager::start(
        vec![config(&s.fake)],
        store,
        Arc::new(TestBrowser::default()),
    )
    .await
    .unwrap();
    wait_state(&m, State::NeedsSignIn).await;
    assert_eq!(
        m.statuses()[0].error.as_deref(),
        Some("unsafe encrypted credential directory")
    );
    m.shutdown();
}

#[tokio::test]
async fn discovery_pkce_refresh_only_persistence_retry_and_reboot() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    assert_eq!(m.statuses()[0].account.as_deref(), Some("test-account"));
    assert_eq!(m.statuses()[0].scopes, ["read", "offline_access"]);
    assert!(!lock(&s.fake.challenge).is_empty());
    let redirect = url::Url::parse(&lock(&s.fake.redirect)).unwrap();
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", redirect.port().unwrap()))
            .await
            .is_err()
    );
    let saved = format!("{:?}", lock(&store.values));
    assert!(saved.contains("REFRESH_SECRET"));
    assert!(!saved.contains("UPSTREAM_SECRET"));
    s.fake.reject.store(true, Ordering::SeqCst);
    assert!(
        roundtrip(&m, Arc::default(), initialize(1))
            .await
            .unwrap()
            .get("result")
            .is_some()
    );
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    let public = serde_json::to_string(&m.link()).unwrap();
    assert!(!public.contains("UPSTREAM_SECRET") && !public.contains("REFRESH_SECRET"));
    m.shutdown();
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let restarted = Manager::start(vec![config(&s.fake)], store.clone(), browser.clone())
        .await
        .unwrap();
    wait_state(&restarted, State::Ready).await;
    assert!(lock(&browser.opened).is_none());
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 2);
    restarted.action("notes", Action::SignOut).await.unwrap();
    assert!(lock(&store.values).is_empty());
    restarted.shutdown();
}
#[tokio::test]
async fn oidc_identity_requires_valid_signature_audience_issuer_expiry_and_nonce() {
    for invalid in 0..=5 {
        let s = server().await;
        s.fake.id_tokens.store(true, Ordering::SeqCst);
        s.fake.bad_nonce.store(invalid == 1, Ordering::SeqCst);
        s.fake.invalid_id.store(invalid, Ordering::SeqCst);
        let store = Arc::new(MemoryStore::default());
        let m = manager(&s.fake, store.clone()).await;
        let result = m.action("notes", Action::SignIn).await;
        if invalid != 0 {
            assert!(result.is_err());
            assert!(lock(&store.values).is_empty());
        } else {
            result.unwrap();
            assert_eq!(m.statuses()[0].account.as_deref(), Some("verified-account"));
            for value in lock(&store.values).values() {
                if let Ok(value) = serde_json::from_str::<Value>(value) {
                    assert!(value.get("id_token").is_none());
                }
            }
        }
        m.shutdown();
    }
}
#[tokio::test]
async fn signing_in_cannot_reuse_previous_accounts_access() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let browser = Arc::new(TestBrowser::default());
    let m = Manager::start(vec![config(&s.fake)], store, browser.clone())
        .await
        .unwrap();
    wait_state(&m, State::NeedsSignIn).await;
    m.action("notes", Action::SignIn).await.unwrap();
    browser.hold.store(true, Ordering::SeqCst);
    let pending = {
        let m = m.clone();
        tokio::spawn(async move { m.action("notes", Action::SignIn).await })
    };
    wait_state(&m, State::SigningIn).await;
    assert!(roundtrip(&m, Arc::default(), initialize(1)).await.is_err());
    m.action("notes", Action::Cancel).await.unwrap();
    assert!(pending.await.unwrap().is_err());
    m.shutdown();
}

#[tokio::test]
async fn optional_pkce_metadata_never_downgrades_from_s256() {
    for mode in [1, 2] {
        let s = server().await;
        s.fake.pkce_metadata.store(mode, Ordering::SeqCst);
        let store = Arc::new(MemoryStore::default());
        let m = manager(&s.fake, store.clone()).await;
        let result = m.action("notes", Action::SignIn).await;
        if mode == 1 {
            result.unwrap();
            assert!(!lock(&s.fake.challenge).is_empty());
        } else {
            assert!(result.is_err());
            assert!(lock(&store.values).is_empty());
        }
        m.shutdown();
    }
}

#[tokio::test]
async fn oidc_fallback_refresh_failure_and_second_401_fail_closed() {
    for bad_refresh in [true, false] {
        let s = server().await;
        s.fake.oidc_only.store(true, Ordering::SeqCst);
        let m = manager(&s.fake, Arc::default()).await;
        m.action("notes", Action::SignIn).await.unwrap();
        s.fake.bad_refresh.store(bad_refresh, Ordering::SeqCst);
        s.fake.reject_always.store(true, Ordering::SeqCst);
        assert!(
            roundtrip(&m, Arc::default(), initialize(1))
                .await
                .unwrap_err()
                .contains("needs sign-in")
        );
        assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(m.statuses()[0].state, State::NeedsSignIn);
        assert!(
            !serde_json::to_string(&m.link())
                .unwrap()
                .contains("SECRET_MUST_NOT_LEAK")
        );
        m.shutdown();
    }
}
#[tokio::test]
async fn signout_wins_over_delayed_startup_read() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let first = manager(&s.fake, store.clone()).await;
    first.action("notes", Action::SignIn).await.unwrap();
    first.shutdown();
    store.read.arm();
    let m = Manager::start(
        vec![config(&s.fake)],
        store.clone(),
        Arc::new(TestBrowser::default()),
    )
    .await
    .unwrap();
    store.read.entered.notified().await;
    m.action("notes", Action::SignOut).await.unwrap();
    store.read.release.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(m.statuses()[0].state, State::SignedOut);
    assert!(lock(&store.values).is_empty());
    m.shutdown();
}
#[tokio::test]
async fn signout_wins_over_refresh_and_test_without_action_lock() {
    for action in [Action::Refresh, Action::Test] {
        let s = server().await;
        let store = Arc::new(MemoryStore::default());
        let m = manager(&s.fake, store.clone()).await;
        m.action("notes", Action::SignIn).await.unwrap();
        let gate = if matches!(action, Action::Refresh) {
            &s.fake.refresh_gate
        } else {
            &s.fake.request_gate
        };
        gate.arm();
        let task = {
            let m = m.clone();
            tokio::spawn(async move { m.action("notes", action).await })
        };
        gate.entered.notified().await;
        tokio::time::timeout(Duration::from_secs(1), m.action("notes", Action::SignOut))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.await.unwrap().unwrap_err(), "signed out");
        gate.release.notify_one();
        assert_eq!(m.statuses()[0].state, State::SignedOut);
        assert!(lock(&store.values).is_empty());
        m.shutdown();
    }
}
#[tokio::test]
async fn callback_cancel_and_bad_state_close_listener_and_cannot_persist() {
    for bad in [false, true] {
        let s = server().await;
        let store = Arc::new(MemoryStore::default());
        let browser = Arc::new(TestBrowser::default());
        browser.hold.store(!bad, Ordering::SeqCst);
        browser.bad_state.store(bad, Ordering::SeqCst);
        let m = Manager::start(vec![config(&s.fake)], store.clone(), browser.clone())
            .await
            .unwrap();
        wait_state(&m, State::NeedsSignIn).await;
        let task = {
            let m = m.clone();
            tokio::spawn(async move { m.action("notes", Action::SignIn).await })
        };
        browser.gate.entered.notified().await;
        let auth = url::Url::parse(lock(&browser.opened).as_ref().unwrap()).unwrap();
        let query: HashMap<_, _> = auth.query_pairs().into_owned().collect();
        let callback = url::Url::parse(&query["redirect_uri"]).unwrap();
        if !bad {
            m.action("notes", Action::Cancel).await.unwrap();
        }
        assert!(task.await.unwrap().is_err());
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", callback.port().unwrap()))
                .await
                .is_err()
        );
        assert!(lock(&store.values).is_empty());
        m.shutdown();
    }
}
#[tokio::test]
async fn signout_orders_native_style_uncancellable_write_before_clear() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    store.write.arm();
    let signin = {
        let m = m.clone();
        tokio::spawn(async move { m.action("notes", Action::SignIn).await })
    };
    store.write.entered.notified().await;
    let signout = {
        let m = m.clone();
        tokio::spawn(async move { m.action("notes", Action::SignOut).await })
    };
    wait_state(&m, State::SignedOut).await;
    assert!(signin.await.unwrap().is_err());
    store.write.release.notify_one();
    signout.await.unwrap().unwrap();
    assert!(lock(&store.values).is_empty());
    m.shutdown();
}
#[tokio::test]
async fn storage_failure_never_enables_access_or_persists_access_token() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    store.broken.store(true, Ordering::SeqCst);
    assert!(m.action("notes", Action::SignIn).await.is_err());
    assert!(roundtrip(&m, Arc::default(), initialize(1)).await.is_err());
    assert!(lock(&store.values).is_empty());
    m.shutdown();
}

#[tokio::test]
async fn configuration_change_cannot_reuse_credentials_but_signout_still_removes_them() {
    let first = server().await;
    let second = server().await;
    let store = Arc::new(MemoryStore::default());
    let old = manager(&first.fake, store.clone()).await;
    old.action("notes", Action::SignIn).await.unwrap();
    old.shutdown();
    let changed = manager(&second.fake, store.clone()).await;
    assert_eq!(first.fake.refreshes.load(Ordering::SeqCst), 0);
    assert_eq!(second.fake.refreshes.load(Ordering::SeqCst), 0);
    changed.action("notes", Action::SignOut).await.unwrap();
    assert!(lock(&store.values).is_empty());
    changed.shutdown();
}
#[tokio::test]
async fn initialize_test_consumes_first_sse_result_not_stream_close() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    s.fake.sse.store(true, Ordering::SeqCst);
    for mixed in [false, true] {
        s.fake.mixed_sse.store(mixed, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), m.action("notes", Action::Test))
            .await
            .unwrap()
            .unwrap();
    }
    m.shutdown();
}
fn endpoint() -> push_bridge_control::Endpoint {
    crate::revised_tests::endpoint()
}
#[cfg(windows)]
#[tokio::test]
async fn connections_pipe_has_only_current_user_and_system_dacl() {
    let endpoint = endpoint();
    let listener = push_bridge_control::transport::Listener::bind(&endpoint).unwrap();
    let sddl = listener.dacl_sddl().unwrap();
    let sid = push_bridge_control::transport::current_user_sid().unwrap();
    assert!(sddl.starts_with("D:P"), "{sddl}");
    assert_eq!(sddl.matches("(A;").count(), 2, "{sddl}");
    let mut actual = listener.dacl_user_sids().unwrap();
    let mut expected = vec![sid, "S-1-5-18".into()];
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected, "{sddl}");
    assert!(
        !sddl.contains(";;;WD)") && !sddl.contains(";;;AU)"),
        "{sddl}"
    );
}
async fn ipc(
    endpoint: &push_bridge_control::Endpoint,
) -> (
    tokio::io::WriteHalf<push_bridge_control::transport::Stream>,
    BufReader<tokio::io::ReadHalf<push_bridge_control::transport::Stream>>,
) {
    let mut pipe = push_bridge_control::transport::connect_same_user(endpoint)
        .await
        .unwrap();
    adapter::write_message(&mut pipe, &json!({"connect":"notes"}))
        .await
        .unwrap();
    let (r, w) = tokio::io::split(pipe);
    (w, BufReader::new(r))
}
async fn receive<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R, id: u64) -> Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let bytes = adapter::read_message(reader, crate::MAX_MESSAGE)
                .await
                .unwrap()
                .unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(!text.contains("UPSTREAM_SECRET") && !text.contains("REFRESH_SECRET"));
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == id {
                return value;
            }
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn real_pipe_json_sse_large_messages_concurrent_sessions_and_signout() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let mut sessions = Vec::new();
    for n in 1..=3 {
        let (mut writer, mut reader) = ipc(&endpoint).await;
        adapter::write_message(&mut writer, &initialize(n))
            .await
            .unwrap();
        assert!(receive(&mut reader, n).await.get("result").is_some());
        sessions.push((writer, reader));
    }
    let payload = "x".repeat(1024 * 1024);
    for (n, (writer, _)) in sessions.iter_mut().enumerate() {
        adapter::write_message(
            writer,
            &json!({"jsonrpc":"2.0","id":n+10,"method":"tools/call","params":{"large":payload}}),
        )
        .await
        .unwrap();
    }
    let mut ids = BTreeSet::new();
    for (n, (_, reader)) in sessions.iter_mut().enumerate() {
        let result = receive(reader, (n + 10) as u64).await;
        assert_eq!(
            result["result"]["echo"]["large"].as_str().unwrap().len(),
            payload.len()
        );
        ids.insert(result["result"]["session"].as_str().unwrap().to_owned());
    }
    assert_eq!(ids.len(), 3);
    s.fake.sse.store(true, Ordering::SeqCst);
    let (writer, reader) = &mut sessions[0];
    adapter::write_message(writer, &json!({"jsonrpc":"2.0","id":100,"method":"ping"}))
        .await
        .unwrap();
    assert!(receive(reader, 100).await.get("result").is_some());
    s.fake.request_gate.arm();
    adapter::write_message(writer, &json!({"jsonrpc":"2.0","id":101,"method":"ping"}))
        .await
        .unwrap();
    s.fake.request_gate.entered.notified().await;
    m.action("notes", Action::SignOut).await.unwrap();
    assert_eq!(receive(reader, 101).await["error"]["message"], "signed out");
    s.fake.request_gate.release.notify_one();
    m.shutdown();
}
#[tokio::test]
async fn real_pipe_unknown_connection_and_partial_input_survives_other_reply() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let (mut w, mut r) = ipc(&endpoint).await;
    adapter::write_message(&mut w, &initialize(1))
        .await
        .unwrap();
    w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,")
        .await
        .unwrap();
    receive(&mut r, 1).await;
    w.write_all(b"\"method\":\"ping\"}\n").await.unwrap();
    assert!(receive(&mut r, 2).await.get("result").is_some());
    let mut stream = push_bridge_control::transport::connect_same_user(&endpoint)
        .await
        .unwrap();
    adapter::write_message(&mut stream, &json!({"connect":"unknown"}))
        .await
        .unwrap();
    adapter::write_message(&mut stream, &initialize(3))
        .await
        .unwrap();
    let value = receive(&mut BufReader::new(stream), 3).await;
    assert_eq!(value["error"]["message"], "unknown connection in tray");
    m.shutdown();
}

#[tokio::test]
async fn adapter_uses_negotiated_not_requested_protocol_for_subsequent_requests() {
    let s = server().await;
    s.fake
        .require_negotiated_version
        .store(true, Ordering::SeqCst);
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let (mut writer, mut reader) = ipc(&endpoint).await;
    let mut init = initialize(1);
    init["params"]["protocolVersion"] = json!("2025-11-25");
    adapter::write_message(&mut writer, &init).await.unwrap();
    receive(&mut reader, 1).await;
    adapter::write_message(
        &mut writer,
        &json!({"jsonrpc":"2.0","id":9,"method":"ping"}),
    )
    .await
    .unwrap();
    assert!(receive(&mut reader, 9).await.get("result").is_some());
    m.shutdown();
}

#[tokio::test]
async fn many_adapter_event_streams_do_not_starve_tool_requests() {
    let s = server().await;
    s.fake.get_events.store(true, Ordering::SeqCst);
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let mut sessions = Vec::new();
    for _ in 0..32 {
        let (mut writer, mut reader) = ipc(&endpoint).await;
        adapter::write_message(&mut writer, &initialize(1))
            .await
            .unwrap();
        receive(&mut reader, 1).await;
        adapter::write_message(
            &mut writer,
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await
        .unwrap();
        let data = tokio::time::timeout(
            Duration::from_secs(3),
            adapter::read_message(&mut reader, crate::MAX_MESSAGE),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let notification: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(notification["method"], "notifications/tools/list_changed");
        assert!(
            notification
                .pointer("/params/session")
                .and_then(Value::as_str)
                .is_some()
        );
        sessions.push((writer, reader));
    }
    let (writer, reader) = &mut sessions[0];
    adapter::write_message(writer, &json!({"jsonrpc":"2.0","id":9,"method":"ping"}))
        .await
        .unwrap();
    assert!(receive(reader, 9).await.get("result").is_some());
    m.shutdown();
}

#[tokio::test]
async fn real_ipc_truncated_sse_returns_error_instead_of_hanging() {
    let s = server().await;
    s.fake.incomplete_sse.store(true, Ordering::SeqCst);
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let (mut writer, mut reader) = ipc(&endpoint).await;
    adapter::write_message(&mut writer, &initialize(1))
        .await
        .unwrap();
    assert!(receive(&mut reader, 1).await.get("error").is_some());
    m.shutdown();
}

#[tokio::test]
async fn event_stream_reconnect_uses_last_event_id_per_adapter() {
    let s = server().await;
    s.fake.get_events.store(true, Ordering::SeqCst);
    s.fake.close_events.store(true, Ordering::SeqCst);
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = endpoint();
    m.serve_endpoint(endpoint.clone()).await.unwrap();
    let (mut writer, mut reader) = ipc(&endpoint).await;
    adapter::write_message(&mut writer, &initialize(1))
        .await
        .unwrap();
    receive(&mut reader, 1).await;
    adapter::write_message(
        &mut writer,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await
    .unwrap();
    for _ in 0..2 {
        tokio::time::timeout(
            Duration::from_secs(3),
            adapter::read_message(&mut reader, crate::MAX_MESSAGE),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    }
    assert_eq!(&*lock(&s.fake.get_ids), &["", "event-1"]);
    m.shutdown();
}
#[cfg(windows)]
#[tokio::test]
#[ignore = "creates and corrupts only isolated synthetic native credentials"]
async fn native_store_corrupt_synthetic_credential_fails_closed() {
    let s = server().await;
    let name = format!("native-{}-{}", std::process::id(), now());
    let store = Arc::new(store::SyntheticStore::new(format!("v2/{name}")));
    s.fake.refresh_padding.store(4096, Ordering::SeqCst);
    let mut config = config(&s.fake);
    config.name = name.clone();
    let m = Manager::start(
        vec![config.clone()],
        store.clone(),
        Arc::new(TestBrowser::default()),
    )
    .await
    .unwrap();
    wait_state(&m, State::NeedsSignIn).await;
    m.action(&name, Action::SignIn).await.unwrap();
    let index = m.connections[&name].key.clone();
    let account = store.get(&index).await.unwrap().unwrap();
    let saved = store.get(&account).await.unwrap().unwrap();
    assert!(saved.contains("REFRESH_SECRET") && !saved.contains("UPSTREAM_SECRET"));
    s.fake.refresh_padding.store(16384, Ordering::SeqCst);
    m.action(&name, Action::Refresh).await.unwrap();
    assert!(store.get(&account).await.unwrap().unwrap().len() > 16384);
    m.shutdown();
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let m = Manager::start(vec![config.clone()], store.clone(), browser.clone())
        .await
        .unwrap();
    wait_state(&m, State::Ready).await;
    assert!(lock(&browser.opened).is_none());
    let c = &m.connections[&name];
    let epoch = lock(&c.session).epoch.clone();
    let (tx, mut rx) = mpsc::channel(16);
    m.forward(c, &epoch, Arc::default(), &initialize(1), &tx)
        .await
        .unwrap();
    assert!(rx.recv().await.unwrap().get("result").is_some());
    // Same-user native APIs can modify their own entries. Corruption is not trusted.
    store.set(&account, "not a credential").await.unwrap();
    m.shutdown();
    let restarted = Manager::start(
        vec![config],
        store.clone(),
        Arc::new(TestBrowser::default()),
    )
    .await
    .unwrap();
    wait_state(&restarted, State::NeedsSignIn).await;
    let connection = &restarted.connections[&name];
    let epoch = lock(&connection.session).epoch.clone();
    assert!(restarted.access(connection, &epoch, false).await.is_err());
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 2);
    restarted.action(&name, Action::SignOut).await.unwrap();
    assert!(store.get(&account).await.unwrap().is_none());
    assert!(store.get(&index).await.unwrap().is_none());
    restarted.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires explicit CODA_TEST_EXE, BRIDGE_TEST_EXE and TRAY_TEST_EXE; synthetic fixtures only"]
async fn production_coda_bridge_launcher_stdio_and_project_isolation() {
    use push_bridge::coda::{
        backend::serve_command,
        framing::{FrameReader, write_frame},
        mcp_config::write_backend_mcp_config,
    };
    use push_bridge::{backend::PermissionMode, config::CodaConfig};
    let coda =
        std::env::var_os("CODA_TEST_EXE").expect("explicit production Coda executable required");
    let bridge =
        std::env::var_os("BRIDGE_TEST_EXE").expect("explicit newly built adapter required");
    let tray =
        std::env::var_os("TRAY_TEST_EXE").expect("explicit newly built callback relay required");
    let root = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("coda-connections-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let mut cfg = config(&s.fake);
    cfg.redirect = Some(crate::Redirect::Scheme(
        "com.push-messenger.test.production://auth".into(),
    ));
    let browser = Arc::new(TestBrowser::default());
    browser.hold.store(true, Ordering::SeqCst);
    let m = Manager::start(vec![cfg], store, browser.clone())
        .await
        .unwrap();
    // Bind before starting Coda: an already-running real tray makes this test fail,
    // never attach to it or read its configuration/credentials.
    m.serve_discovery()
        .await
        .expect("test requires unused tray connection endpoint");
    let signing_manager = m.clone();
    let signing =
        tokio::spawn(async move { signing_manager.action("notes", Action::SignIn).await });
    browser.gate.entered.notified().await;
    let auth = lock(&browser.opened).clone().unwrap();
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(auth)
        .send()
        .await
        .unwrap();
    let callback = response.headers()["location"].to_str().unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(tray)
            .arg("--oauth-callback")
            .arg(callback)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("callback relay timed out")
    .unwrap();
    assert!(output.status.success(), "production callback relay failed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("test-code") && !stderr.contains("UPSTREAM_SECRET"));
    signing.await.unwrap().unwrap();
    let user = root.join("user.json");
    let original = r#"{"mcpServers":{"notes":{"command":"MUST_NOT_RUN"}}}"#;
    std::fs::write(&user, original).unwrap();
    let servers = json!({"notes":{"type":"stdio","command":std::path::PathBuf::from(&bridge),"args":["connect","notes"]}});
    let generated = root.join("generated");
    write_backend_mcp_config(&generated, Some(&user), None, servers.as_object().unwrap()).unwrap();
    let mut children = Vec::new();
    for (n, isolate) in [false, true].into_iter().enumerate() {
        let project = root.join(format!("project-{n}"));
        let home = root.join(format!("home-{n}"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(project.join(".mcp.json"),serde_json::to_vec(&json!({"mcpServers":{
            "project-fixture":{"command":std::path::PathBuf::from(&bridge),"args":["connect","notes"]}
        }})).unwrap()).unwrap();
        let config = CodaConfig {
            exe: coda.clone().into(),
            args: vec![
                "--api-key".into(),
                "synthetic-never-used".into(),
                "--endpoint".into(),
                s.fake.base.clone(),
            ],
        };
        let mut command = serve_command(&config, &project, PermissionMode::Default, &[]);
        command.env_clear();
        for key in ["SystemRoot", "SystemDrive", "WINDIR", "PATH"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "CODA_HOME",
            "LOCALAPPDATA",
            "APPDATA",
            "TEMP",
            "TMP",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
        ] {
            command.env(key, &home);
        }
        // CODA_HOME alone does NOT isolate Coda's user MCP layer.
        command
            .env("CODA_USER_MCP_DIR", &generated)
            .env("CODA_MCP_CONNECT_TIMEOUT", "5");
        command.env("CODA_DISABLE_PROJECT_MCP", if isolate { "1" } else { "0" });
        command.stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let reader = FrameReader::new(child.stdout.take().unwrap());
        write_frame(
            &mut input,
            &json!({"jsonrpc":"2.0","id":1,"method":"mcp/list","params":{}}),
        )
        .await
        .unwrap();
        children.push((child, input, reader, isolate));
    }
    for (mut child, _input, mut reader, isolate) in children {
        let reply = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let value = reader.next().await.unwrap().expect("Coda protocol ended");
                if value["id"] == 1 {
                    break value;
                }
            }
        })
        .await
        .expect("production Coda MCP setup timed out");
        let list = reply
            .pointer("/result/servers")
            .and_then(Value::as_array)
            .unwrap();
        let notes = list
            .iter()
            .find(|v| v["name"] == "notes")
            .expect("injected connection");
        assert_eq!(notes["transport"], "stdio", "{reply}");
        assert_eq!(notes["runtimeStatus"], "connected", "{reply}");
        assert_eq!(notes["toolCount"], 1, "{reply}");
        assert_eq!(
            list.iter().any(|v| v["name"] == "project-fixture"),
            !isolate,
            "{reply}"
        );
        child.kill().await.unwrap();
        let _ = child.wait().await;
        let mut stderr = String::new();
        use tokio::io::AsyncReadExt;
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .await
            .unwrap();
        assert!(!stderr.contains("UPSTREAM_SECRET") && !stderr.contains("REFRESH_SECRET"));
    }
    assert!(s.fake.sessions.load(Ordering::SeqCst) >= 3);
    assert_eq!(std::fs::read_to_string(user).unwrap(), original);
    m.shutdown();
}
