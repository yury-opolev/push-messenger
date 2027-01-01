use std::sync::Mutex;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;
use crate::agent_key::{AgentPublicKey, SignerError, assemble_assertion};
use crate::{Client, Config, MemorySecretStore, Platform};

struct TestSigner;

impl AgentSigner for TestSigner {
    fn sign(&self, claims: &AgentClaims) -> Result<String, SignerError> {
        let key = AgentPublicKey {
            x: [1; 32],
            y: [2; 32],
        };
        assemble_assertion(&key, claims, |_| Ok([7; 64]))
    }
}

/// What auth-svc got: each body, with the claims of its assertion in place of the token.
#[derive(Clone, Default)]
struct Got(Arc<Mutex<Vec<(&'static str, Value)>>>);

impl Got {
    fn note(&self, path: &'static str, mut body: Value) {
        if let Some(token) = body["token"].as_str() {
            let claims = token.split('.').nth(1).unwrap();
            let claims = URL_SAFE_NO_PAD.decode(claims).unwrap();
            let claims: Value = serde_json::from_slice(&claims).unwrap();
            body["token"] = json!([claims["aud"], claims["act"], claims["sid"]]);
        }
        self.0.lock().unwrap().push((path, body));
    }

    fn take(&self) -> Vec<(&'static str, Value)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

const COMPUTER: &str = "01941f29-7c00-7000-8000-000000000001";
const AGENT: &str = "01941f29-7c00-7000-8000-000000000002";

/// The routes of auth-svc that a computer and its sessions call.
async fn auth_svc() -> (String, Got) {
    async fn connect(State(got): State<Got>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        got.note("connect", body);
        (
            StatusCode::CREATED,
            Json(json!({ "computer_id": COMPUTER })),
        )
    }
    async fn disconnect(State(got): State<Got>, Json(body): Json<Value>) -> StatusCode {
        got.note("disconnect", body);
        StatusCode::NO_CONTENT
    }
    async fn session(State(got): State<Got>, Json(body): Json<Value>) -> Json<Value> {
        got.note("session", body);
        Json(json!({ "user_id": AGENT, "registration_token": "registration", "created": true }))
    }
    async fn others(headers: HeaderMap) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer access");
        Json(
            json!({ "sessions": [{ "user_id": AGENT, "display_name": "Fix the build",
            "computer_id": COMPUTER, "computer_name": "Desk", "online": null },
            { "user_id": AGENT, "handle": "s-one", "display_name": "Docs",
            "computer_id": COMPUTER, "computer_name": "Desk", "online": true }] }),
        )
    }
    async fn device(State(got): State<Got>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
        assert_eq!(headers["authorization"], "Bearer registration");
        got.note("device", Value::Null);
        let tokens = json!({ "user_id": AGENT, "device_id": Uuid::now_v7(), "token_type": "Bearer",
            "access_token": "access", "expires_in_s": 900, "refresh_token": "refresh",
            "refresh_expires_in_s": 900 });
        (StatusCode::CREATED, Json(tokens))
    }
    let got = Got::default();
    let settings = json!({ "audience": "push", "web_url": "https://chat.example.com" });
    let router = Router::new()
        .route("/v1/computers/config", get(async || Json(settings)))
        .route("/v1/computers", post(connect))
        .route("/v1/computers/disconnect", post(disconnect))
        .route("/v1/computers/sessions", post(session).get(others))
        .route("/v1/devices", post(device))
        .with_state(got.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, got)
}

#[tokio::test]
async fn a_computer_connects_both_ways_and_leaves() {
    let (url, got) = auth_svc().await;
    let api = ComputerApi::new(&url, None, false).unwrap();
    let config = api.config().await.unwrap();
    assert_eq!(config.audience, "push");
    assert_eq!(config.web_url.as_deref(), Some("https://chat.example.com"));

    let signer: Arc<dyn AgentSigner> = Arc::new(TestSigner);
    let granted = ConnectCode::Granted {
        code: "c",
        verifier: "v",
    };
    let id = api.connect(&signer, "push", &granted).await.unwrap();
    assert_eq!(id.to_string(), COMPUTER);
    let typed = ConnectCode::Typed {
        code: "t",
        name: "Desk",
    };
    api.connect(&signer, "push", &typed).await.unwrap();
    api.disconnect(&signer, "push").await.unwrap();
    let connect = json!(["push", "connect", null]);
    assert_eq!(
        got.take(),
        [
            (
                "connect",
                json!({ "token": connect, "code": "c", "verifier": "v" })
            ),
            (
                "connect",
                json!({ "token": connect, "enrollment_code": "t", "name": "Desk" })
            ),
            (
                "disconnect",
                json!({ "token": ["push", "disconnect", null] })
            ),
        ]
    );
}

#[tokio::test]
async fn a_session_signs_in_on_a_new_device_each_time_and_sees_the_others() {
    let (url, got) = auth_svc().await;
    let mut config = Config::new(&url, "ws://127.0.0.1:1/v1/socket", ":memory:");
    config.allow_insecure_transport = true;
    let (client, _events) = Client::open(config, Arc::new(MemorySecretStore::default())).unwrap();
    let sign_in = SessionSignIn {
        signer: Arc::new(TestSigner),
        audience: "push".to_owned(),
        reference: "0123456789abcdef".to_owned(),
        display_name: "Fix the build".to_owned(),
    };
    let sign_in = || client.sign_in_session(sign_in.clone(), "Session", Platform::Desktop);
    let first = sign_in().await.unwrap();
    let second = sign_in().await.unwrap();
    assert_eq!(first.user_id, second.user_id);
    assert_ne!(first.device_id, second.device_id);
    let session = (
        "session",
        json!({ "token": ["push", "session", "0123456789abcdef"],
        "display_name": "Fix the build" }),
    );
    let device = ("device", Value::Null);
    let once = [session, device];
    assert_eq!(got.take(), [once.clone(), once].concat());

    let others = client.other_sessions().await.unwrap();
    assert_eq!(others[0].display_name, "Fix the build");
    assert_eq!(
        (others[0].computer_name.as_str(), others[0].online),
        ("Desk", None)
    );
    let handles: Vec<_> = others.iter().map(|one| one.handle.as_deref()).collect();
    assert_eq!(handles, [None, Some("s-one")], "an older server has none");
    client.close().await.unwrap();
}

#[tokio::test]
async fn the_state_of_a_computer_is_read_and_an_unknown_one_is_an_error() {
    let signer: Arc<dyn AgentSigner> = Arc::new(TestSigner);
    for (answer, expected) in [
        (
            json!({ "state": "waiting" }),
            Some(ComputerConnection::Waiting),
        ),
        (json!({ "state": "over" }), Some(ComputerConnection::Over)),
        (
            json!({ "state": "connected", "computer_id": COMPUTER }),
            Some(ComputerConnection::Connected(COMPUTER.parse().unwrap())),
        ),
        (json!({ "state": "connected" }), None),
        (json!({ "state": "paused" }), None),
    ] {
        let got = Got::default();
        let notes = got.clone();
        let status = async move |Json(body): Json<Value>| {
            notes.note("status", body);
            Json(answer)
        };
        let router = Router::new().route("/v1/computers/status", post(status));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let api = ComputerApi::new(&url, None, false).unwrap();
        assert_eq!(api.state(&signer, "push").await.ok(), expected);
        let asked = json!({ "token": ["push", "status", null] });
        assert_eq!(got.take(), [("status", asked)]);
    }
}

#[test]
fn the_key_is_not_used_over_plain_http_to_another_computer() {
    assert!(ComputerApi::new("http://chat.example.com", None, false).is_err());
}
