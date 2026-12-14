use super::*;

#[tokio::test]
async fn initialize_test_consumes_first_sse_result_without_waiting_for_stream_close() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    s.fake.initialize_sse.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), m.action("notes", Action::Test))
        .await
        .expect("initialize completes on its first SSE result")
        .unwrap();
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    m.shutdown();
}

#[tokio::test]
async fn an_initialize_test_error_does_not_invalidate_a_good_account() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    assert!(m.action("notes", Action::Test).await.is_err());
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    assert!(m.statuses()[0].error.is_some());
    m.shutdown();
}
use axum::{
    Json, Router,
    extract::{Form, State as AxumState},
    routing::{get, post},
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
struct MemoryStore(std::sync::Mutex<HashMap<String, String>>);
#[async_trait::async_trait]
impl TokenStore for MemoryStore {
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    async fn clear(&self, key: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

struct TestBrowser;
#[async_trait::async_trait]
impl Browser for TestBrowser {
    async fn open(&self, url: &str) -> Result<(), String> {
        let url = url.to_owned();
        tokio::spawn(async move {
            reqwest::get(url).await.unwrap();
        });
        Ok(())
    }
}

#[derive(Clone)]
struct Fake {
    base: String,
    refreshes: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
    bad_refresh: Arc<AtomicBool>,
    verifier: Arc<std::sync::Mutex<String>>,
    challenge: Arc<std::sync::Mutex<String>>,
    slow: Arc<AtomicBool>,
    reject_always: Arc<AtomicBool>,
    oidc_only: Arc<AtomicBool>,
    registrations: Arc<AtomicUsize>,
    initialize_sse: Arc<AtomicBool>,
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
    let fake = Fake {
        base: format!("http://{}", listener.local_addr().unwrap()),
        refreshes: Arc::default(),
        reject: Arc::default(),
        bad_refresh: Arc::default(),
        verifier: Arc::default(),
        challenge: Arc::default(),
        slow: Arc::default(),
        reject_always: Arc::default(),
        oidc_only: Arc::default(),
        registrations: Arc::default(),
        initialize_sse: Arc::default(),
    };
    let routes = Router::new()
        .route("/mcp", get(protected).post(protected).delete(protected))
        .route("/metadata", get(|AxumState(f): AxumState<Fake>| async move {
            Json(serde_json::json!({"resource":format!("{}/mcp", f.base), "authorization_servers":[f.base], "scopes_supported":["read"]}))
        }))
        .route("/.well-known/oauth-authorization-server", get(|AxumState(f): AxumState<Fake>| async move {
            if f.oidc_only.load(Ordering::SeqCst) {return StatusCode::NOT_FOUND.into_response();}
            Json(serde_json::json!({"issuer":f.base, "authorization_endpoint":format!("{}/authorize",f.base),
                "token_endpoint":format!("{}/token",f.base),"userinfo_endpoint":format!("{}/userinfo",f.base),
                "registration_endpoint":format!("{}/register",f.base),"code_challenge_methods_supported":["S256"]})).into_response()
        }))
        .route("/.well-known/openid-configuration",get(|AxumState(f):AxumState<Fake>|async move {
            Json(serde_json::json!({"issuer":f.base,"authorization_endpoint":format!("{}/authorize",f.base),
                "token_endpoint":format!("{}/token",f.base),"userinfo_endpoint":format!("{}/userinfo",f.base),
                "registration_endpoint":format!("{}/register",f.base),"code_challenge_methods_supported":["S256"]}))
        }))
        .route("/register",post(|AxumState(f):AxumState<Fake>,Json(q):Json<serde_json::Value>|async move {
            f.registrations.fetch_add(1,Ordering::SeqCst);
            assert_eq!(q["token_endpoint_auth_method"],"none");
            assert!(q["redirect_uris"][0].as_str().unwrap().starts_with("http://127.0.0.1:"));
            Json(serde_json::json!({"client_id":"dynamically-registered"}))
        }))
        .route("/authorize", get(|AxumState(f): AxumState<Fake>, axum::extract::Query(q): axum::extract::Query<HashMap<String,String>>| async move {
            assert_eq!(q["response_type"], "code");
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["resource"], format!("{}/mcp",f.base));
            *f.challenge.lock().unwrap() = q["code_challenge"].clone();
            let mut redirect = url::Url::parse(&q["redirect_uri"]).unwrap();
            redirect.query_pairs_mut().append_pair("state",&q["state"]).append_pair("code","one-time-code");
            axum::response::Redirect::to(redirect.as_str())
        }))
        .route("/token", post(|AxumState(f): AxumState<Fake>, Form(q): Form<HashMap<String,String>>| async move {
            if q["grant_type"] == "refresh_token" {
                f.refreshes.fetch_add(1,Ordering::SeqCst);
                if f.bad_refresh.load(Ordering::SeqCst) {
                    return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"invalid_grant","error_description":"SECRET_MUST_NOT_LEAK"})));
                }
            } else {
                assert_eq!(q["code"], "one-time-code");
                let verifier = q["code_verifier"].clone();
                use sha2::Digest;
                use base64::Engine;
                assert_eq!(*f.challenge.lock().unwrap(),base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes())));
                *f.verifier.lock().unwrap() = verifier;
            }
            (StatusCode::OK, Json(serde_json::json!({"access_token":"UPSTREAM_SECRET","refresh_token":"REFRESH_SECRET","token_type":"Bearer","expires_in":3600,"scope":"read"})))
        }))
        .route("/userinfo", get(|| async { Json(serde_json::json!({"sub":"test-user","preferred_username":"test-account"})) }))
        .with_state(fake.clone());
    let task = tokio::spawn(async {
        axum::serve(listener, routes).await.unwrap();
    });
    Server { fake, task }
}

async fn protected(AxumState(f): AxumState<Fake>, req: Request) -> Response {
    if req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        != Some("Bearer UPSTREAM_SECRET")
    {
        return Response::builder()
            .status(401)
            .header(
                "WWW-Authenticate",
                format!("Bearer resource_metadata=\"{}/metadata\"", f.base),
            )
            .body(Body::empty())
            .unwrap();
    }
    if f.reject.swap(false, Ordering::SeqCst) || f.reject_always.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let session = req.headers().get("mcp-session-id").cloned();
    let sse = req
        .headers()
        .get("accept")
        .is_some_and(|s| s == "text/event-stream");
    if f.slow.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_secs(35)).await;
    }
    if f.initialize_sse.load(Ordering::SeqCst) {
        let chunks=futures_util::stream::iter([Ok::<_,std::io::Error>(bytes::Bytes::from_static(
            b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\"}}\n\n"
        ))]).chain(futures_util::stream::pending());
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(chunks))
            .unwrap();
    }
    let body = if sse {
        Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(
            bytes::Bytes::from_static(b"data: {\"ok\":true}\n\n"),
        )]))
    } else {
        req.into_body()
    };
    let mut r = Response::new(body);
    if sse {
        r.headers_mut()
            .insert("content-type", "text/event-stream".parse().unwrap());
    }
    if let Some(session) = session {
        r.headers_mut().insert("mcp-session-id", session);
    }
    r
}

fn config(f: &Fake) -> ConnectionConfig {
    ConnectionConfig {
        name: "notes".into(),
        mode: Mode::Oauth {
            url: format!("{}/mcp", f.base),
            client_id: Some("public-client".into()),
            scopes: vec![],
            authority: None,
            broker: crate::Broker::Off,
        },
    }
}

async fn manager(f: &Fake, store: Arc<MemoryStore>) -> Arc<Manager> {
    Manager::start(vec![config(f)], store, Arc::new(TestBrowser))
        .await
        .unwrap()
}

fn request(m: &Manager) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .post(format!("{}mcp/notes", m.link().base_url))
        .bearer_auth(m.link().secret)
}

#[tokio::test]
async fn discovery_pkce_persistence_refresh_retry_and_signout() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    assert_eq!(m.statuses()[0].state, crate::State::NeedsSignIn);
    m.action("notes", Action::SignIn).await.unwrap();
    assert!(!s.fake.verifier.lock().unwrap().is_empty());
    let status = &m.statuses()[0];
    assert_eq!(status.state, crate::State::Ready);
    assert_eq!(status.account.as_deref(), Some("test-account"));
    assert_eq!(status.scopes, ["read"]);
    assert!(status.expires_at.unwrap() > now());
    assert_eq!(
        request(&m)
            .body("hello")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "hello"
    );
    s.fake.reject.store(true, Ordering::SeqCst);
    assert_eq!(request(&m).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    let exposed = format!(
        "{:?}{}",
        m.link(),
        serde_json::to_string(&m.statuses()).unwrap()
    );
    assert!(!exposed.contains("UPSTREAM_SECRET") && !exposed.contains("REFRESH_SECRET"));
    m.shutdown();
    let restarted = manager(&s.fake, store.clone()).await;
    assert_eq!(restarted.statuses()[0].state, crate::State::Ready);
    restarted.action("notes", Action::SignOut).await.unwrap();
    assert_eq!(
        request(&restarted).send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(store.0.lock().unwrap().is_empty());
    restarted.shutdown();
}

#[tokio::test]
async fn refresh_failure_needs_signin_never_echoes_provider_error_or_reprompts() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    s.fake.bad_refresh.store(true, Ordering::SeqCst);
    s.fake.reject.store(true, Ordering::SeqCst);
    assert_eq!(
        request(&m).send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let status = &m.statuses()[0];
    assert!(status.needs_you());
    assert_eq!(status.state, crate::State::NeedsSignIn);
    assert!(
        !serde_json::to_string(status)
            .unwrap()
            .contains("SECRET_MUST_NOT_LEAK")
    );
    for _ in 0..3 {
        assert_eq!(
            request(&m).send().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    m.shutdown();
}

#[tokio::test]
async fn local_capability_host_origin_body_limits_streaming_and_concurrency() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    let endpoint = format!("{}mcp/notes", m.link().base_url);
    let c = reqwest::Client::new();
    assert_eq!(c.post(&endpoint).send().await.unwrap().status(), 401);
    assert_eq!(
        c.post(&endpoint)
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        request(&m)
            .header("host", "evil.test")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        request(&m)
            .header("origin", "null")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let r = request(&m)
        .header("accept", "text/event-stream")
        .header("mcp-session-id", "session-1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["mcp-session-id"], "session-1");
    assert!(!r.headers().contains_key("access-control-allow-origin"));
    assert_eq!(r.text().await.unwrap(), "data: {\"ok\":true}\n\n");
    let payload = "x".repeat(1024 * 1024);
    let responses =
        futures_util::future::join_all((0..4).map(|_| request(&m).body(payload.clone()).send()))
            .await;
    for r in responses {
        assert_eq!(r.unwrap().bytes().await.unwrap().len(), payload.len());
    }
    assert_eq!(
        request(&m)
            .body(vec![0; MAX_BODY + 1])
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(
        url::Url::parse(&m.link().base_url).unwrap().host_str(),
        Some("127.0.0.1")
    );
    let reservation = m.permits.clone().acquire_many_owned(32).await.unwrap();
    assert_eq!(request(&m).send().await.unwrap().status(), 429);
    drop(reservation);
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    if socket.connect("192.0.2.1:9").is_ok() {
        let address = socket.local_addr().unwrap().ip();
        let port = url::Url::parse(&m.link().base_url).unwrap().port().unwrap();
        if !address.is_loopback() {
            assert!(!matches!(
                tokio::time::timeout(
                    Duration::from_millis(500),
                    tokio::net::TcpStream::connect((address, port))
                )
                .await,
                Ok(Ok(_))
            ));
        }
    }
    m.shutdown();
    assert!(c.post(&endpoint).send().await.is_err());
}

#[tokio::test]
async fn expired_persistent_account_refreshes_without_browser_and_serializes_refreshes() {
    let s = server().await;
    let store = Arc::new(MemoryStore::default());
    let m = manager(&s.fake, store.clone()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    m.shutdown();
    {
        let mut saved = store.0.lock().unwrap();
        for value in saved.values_mut() {
            let mut record: serde_json::Value = serde_json::from_str(value).unwrap();
            record["expires_at"] = serde_json::json!(0);
            *value = record.to_string();
        }
    }
    struct NoBrowser;
    #[async_trait::async_trait]
    impl Browser for NoBrowser {
        async fn open(&self, _: &str) -> Result<(), String> {
            panic!("silent refresh must not launch UI")
        }
    }
    let m = Manager::start(vec![config(&s.fake)], store, Arc::new(NoBrowser))
        .await
        .unwrap();
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    // Concurrent backends share one refreshed cache rather than refreshing separately.
    let requests = futures_util::future::join_all((0..8).map(|_| request(&m).send())).await;
    for r in requests {
        assert_eq!(r.unwrap().status(), 200);
    }
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    m.shutdown();
}

#[tokio::test]
async fn a_second_401_stops_after_one_refresh_and_header_timeout_is_bounded() {
    let s = server().await;
    let m = manager(&s.fake, Arc::default()).await;
    m.action("notes", Action::SignIn).await.unwrap();
    s.fake.reject_always.store(true, Ordering::SeqCst);
    assert_eq!(request(&m).send().await.unwrap().status(), 503);
    assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(m.statuses()[0].state, crate::State::NeedsSignIn);
    m.action("notes", Action::SignOut).await.unwrap();
    s.fake.reject_always.store(false, Ordering::SeqCst);
    m.action("notes", Action::SignIn).await.unwrap();
    s.fake.slow.store(true, Ordering::SeqCst);
    let start = std::time::Instant::now();
    assert_eq!(request(&m).send().await.unwrap().status(), 504);
    assert!(start.elapsed() < Duration::from_secs(33));
    assert_eq!(m.statuses()[0].last_status, Some(504));
    assert!(m.statuses()[0].error.is_some());
    m.shutdown();
}

#[tokio::test]
async fn helper_port_readiness_capture_authenticated_front_and_signout() {
    let script = r#"import sys,http.server
print("helper ready",flush=True)
print("Authorization: Bearer HELPER_SECRET",flush=True)
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  self.send_response(200);self.end_headers();self.wfile.write(b"ready")
 def do_POST(self):
  self.send_response(200);self.end_headers();self.wfile.write(b'{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}')
 def log_message(self,*args): pass
http.server.HTTPServer(("127.0.0.1",int(sys.argv[1])),Handler).serve_forever()
"#;
    let config = ConnectionConfig {
        name: "docs".into(),
        mode: Mode::Helper {
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec!["-u".into(), "-c".into(), script.into(), "{port}".into()],
            ready: crate::Ready {
                http_path: "/".into(),
                timeout_s: 3,
            },
        },
    };
    let m = Manager::start(
        vec![config],
        Arc::new(MemoryStore::default()),
        Arc::new(TestBrowser),
    )
    .await
    .unwrap();
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    let endpoint = format!("{}mcp/docs", m.link().base_url);
    let client = reqwest::Client::new();
    assert_eq!(client.post(&endpoint).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .post(&endpoint)
            .bearer_auth(&m.link().secret)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    m.action("docs", Action::Test).await.unwrap();
    let status = &m.statuses()[0];
    assert!(status.output.iter().any(|s| s == "helper ready"));
    assert!(
        !serde_json::to_string(status)
            .unwrap()
            .contains("HELPER_SECRET")
    );
    m.action("docs", Action::SignOut).await.unwrap();
    assert_eq!(
        client
            .post(&endpoint)
            .bearer_auth(&m.link().secret)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(m.statuses()[0].state, crate::State::SignedOut);
    m.shutdown();
}

#[tokio::test]
async fn helper_exits_back_off_and_keep_bounded_output() {
    let config = ConnectionConfig {
        name: "docs".into(),
        mode: Mode::Helper {
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec![
                "-u".into(),
                "-c".into(),
                "import sys,time; print('helper exited',flush=True);time.sleep(.1)".into(),
                "{port}".into(),
            ],
            ready: crate::Ready {
                http_path: "/".into(),
                timeout_s: 1,
            },
        },
    };
    let m = Manager::start(
        vec![config],
        Arc::new(MemoryStore::default()),
        Arc::new(TestBrowser),
    )
    .await
    .unwrap();
    assert_eq!(m.statuses()[0].state, crate::State::Failing);
    let count = m.statuses()[0].output.len();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        m.statuses()[0].output.len(),
        count,
        "no immediate restart loop"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(m.statuses()[0].output.len() > count, "helper was restarted");
    m.action("docs", Action::SignOut).await.unwrap();
    m.shutdown();
}

#[tokio::test]
async fn oidc_discovery_and_public_dynamic_registration_when_no_client_is_given() {
    let s = server().await;
    s.fake.oidc_only.store(true, Ordering::SeqCst);
    let mut config = config(&s.fake);
    if let Mode::Oauth { client_id, .. } = &mut config.mode {
        *client_id = None;
    }
    let m = Manager::start(
        vec![config],
        Arc::new(MemoryStore::default()),
        Arc::new(TestBrowser),
    )
    .await
    .unwrap();
    m.action("notes", Action::SignIn)
        .await
        .expect("OIDC discovery and dynamic public-client registration");
    assert_eq!(s.fake.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    m.shutdown();
}

#[tokio::test]
async fn callback_rejects_bad_state_and_origin_before_accepting_the_valid_code() {
    struct AttackingBrowser;
    #[async_trait::async_trait]
    impl Browser for AttackingBrowser {
        async fn open(&self, url: &str) -> Result<(), String> {
            let auth = url::Url::parse(url).unwrap();
            let q: HashMap<_, _> = auth.query_pairs().into_owned().collect();
            let client = reqwest::Client::new();
            let callback = &q["redirect_uri"];
            assert_eq!(
                client
                    .get(callback)
                    .query(&[("state", "incorrect"), ("code", "forged")])
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
            assert_eq!(
                client
                    .get(callback)
                    .header("origin", "http://evil.test")
                    .query(&[("state", q["state"].as_str()), ("code", "forged")])
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
            TestBrowser.open(url).await
        }
    }
    let s = server().await;
    let m = Manager::start(
        vec![config(&s.fake)],
        Arc::new(MemoryStore::default()),
        Arc::new(AttackingBrowser),
    )
    .await
    .unwrap();
    m.action("notes", Action::SignIn).await.unwrap();
    assert_eq!(m.statuses()[0].state, crate::State::Ready);
    m.shutdown();
}
