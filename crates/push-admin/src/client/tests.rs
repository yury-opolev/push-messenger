use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use serde_json::json;

use super::*;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

async fn serve(status: StatusCode, body: Value) -> (String, Seen) {
    let seen = Seen::default();
    let answer = move |State(seen): State<Seen>, headers: HeaderMap| {
        let body = body.clone();
        async move {
            let bearer = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_string();
            seen.0.lock().unwrap().push(bearer);
            (status, axum::Json(body))
        }
    };
    let app = Router::new()
        .route("/v1/audit/status", get(answer.clone()))
        .route("/v1/audit/exports", post(answer.clone()))
        .route("/v1/audit/loads", post(answer))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

fn client(url: &str) -> Client {
    Client::new(url, Credential("secret-token".into())).unwrap()
}

#[tokio::test]
async fn the_bearer_is_sent_and_the_answer_is_returned() {
    let (url, seen) = serve(StatusCode::OK, json!({ "config_version": "c0ffee" })).await;

    let status = client(&url).status().await.unwrap();
    let exported = client(&url)
        .export(&json!({ "from": "2026-12-01" }))
        .await
        .unwrap();

    assert_eq!(status["config_version"], "c0ffee");
    assert_eq!(exported["config_version"], "c0ffee");
    assert_eq!(
        *seen.0.lock().unwrap(),
        ["Bearer secret-token", "Bearer secret-token"]
    );
}

#[tokio::test]
async fn a_refusal_carries_the_servers_code_and_message() {
    for (status, code) in [
        (401, "unauthorized"),
        (403, "forbidden"),
        (400, "target_not_allowed"),
    ] {
        let body = json!({ "error": code, "message": "no" });
        let (url, _) = serve(StatusCode::from_u16(status).unwrap(), body).await;

        let refused = client(&url).status().await.unwrap_err();

        assert_eq!(
            refused,
            ClientError::Refused {
                status,
                code: code.into(),
                message: "no".into()
            }
        );
    }
}

#[tokio::test]
async fn a_server_that_fails_or_cannot_be_reached_is_a_failure_not_a_refusal() {
    let (url, _) = serve(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "busy", "message": "later" }),
    )
    .await;
    let down = client(&url).status().await.unwrap_err();
    let unreachable = client("http://127.0.0.1:1/").status().await.unwrap_err();

    assert!(
        matches!(&down, ClientError::Failed(reason) if reason.contains("503") && reason.contains("busy"))
    );
    assert_eq!(
        unreachable,
        ClientError::Failed("the server cannot be reached".into())
    );
}

#[test]
fn the_server_must_be_a_web_address_and_the_credential_stays_hidden() {
    assert!(Client::new("ftp://audit", Credential("t".into())).is_err());
    assert!(Client::new("audit:8090", Credential("t".into())).is_err());
    assert_eq!(
        format!("{:?}", Credential("secret-token".into())),
        "Credential(<redacted>)"
    );
}

#[test]
fn errors_read_as_plain_sentences() {
    let refused = ClientError::Refused {
        status: 403,
        code: "forbidden".into(),
        message: "not an audit admin".into(),
    };

    assert_eq!(
        refused.to_string(),
        "refused (403 forbidden): not an audit admin"
    );
    assert_eq!(ClientError::Failed("down".into()).to_string(), "down");
}

#[tokio::test]
async fn a_load_posts_to_the_loads_route_with_the_bearer() {
    let (url, seen) = serve(StatusCode::OK, json!({ "loaded": [] })).await;

    let loaded = client(&url)
        .load(&json!({ "from": "2026-12-01" }))
        .await
        .unwrap();

    assert_eq!(loaded["loaded"], json!([]));
    assert_eq!(*seen.0.lock().unwrap(), ["Bearer secret-token"]);
}
