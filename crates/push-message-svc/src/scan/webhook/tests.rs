use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use futures_util::stream;
use push_domain::{AttachmentId, ByteStream, DomainError};

use super::*;
use crate::files_config::FilesConfig;

/// The headers and body of each request the fake scanner got.
type Seen = Arc<Mutex<Vec<(HeaderMap, Vec<u8>)>>>;

/// What the fake scanner answers and what it was sent.
#[derive(Clone)]
struct Fake {
    status: StatusCode,
    answer: &'static str,
    delay: Duration,
    seen: Seen,
}

async fn handle(State(fake): State<Fake>, headers: HeaderMap, body: Bytes) -> (StatusCode, String) {
    fake.seen.lock().unwrap().push((headers, body.to_vec()));
    tokio::time::sleep(fake.delay).await;
    (fake.status, fake.answer.to_owned())
}

async fn serve(status: u16, answer: &'static str, delay: Duration) -> (String, Fake) {
    let fake = Fake {
        status: StatusCode::from_u16(status).unwrap(),
        answer,
        delay,
        seen: Arc::default(),
    };
    let router = Router::new()
        .route("/scan", post(handle))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/scan", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (url, fake)
}

fn scanner(url: &str, timeout_seconds: &str) -> WebhookScanner {
    let variables: HashMap<&str, &str> = HashMap::from([
        ("PUSH_ATTACHMENT_SCAN_MODE", "hook"),
        ("PUSH_ATTACHMENT_SCAN_URL", url),
        ("PUSH_ATTACHMENT_SCAN_ALLOW_HTTP", "true"),
        ("PUSH_ATTACHMENT_SCAN_TOKEN", "s3cret"),
        ("PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS", timeout_seconds),
    ]);
    let files = FilesConfig::from_lookup(&|name| variables.get(name).map(|v| (*v).to_owned()));
    WebhookScanner::new(&files.unwrap().scan).unwrap()
}

fn body(parts: &[&'static [u8]]) -> ByteStream {
    let parts: Vec<Bytes> = parts.iter().map(|part| Bytes::from_static(part)).collect();
    Box::pin(stream::iter(parts.into_iter().map(Ok)))
}

async fn verdict_of(status: u16, answer: &'static str) -> Verdict {
    let (url, _) = serve(status, answer, Duration::ZERO).await;
    scanner(&url, "5")
        .scan(AttachmentId::new(), body(&[b"bytes"]))
        .await
}

#[tokio::test]
async fn the_bytes_go_to_the_scanner_with_the_id_and_the_token_and_nothing_else() {
    let (url, fake) = serve(200, r#"{"verdict":"clean"}"#, Duration::ZERO).await;
    let id = AttachmentId::new();

    let verdict = scanner(&url, "5")
        .scan(id, body(&[b"hello ", b"world"]))
        .await;

    assert_eq!(verdict, Verdict::Clean);
    let seen = fake.seen.lock().unwrap();
    let (headers, bytes) = &seen[0];
    assert_eq!(bytes, b"hello world");
    assert_eq!(headers["authorization"], "Bearer s3cret");
    assert_eq!(headers["x-attachment-id"], id.0.to_string().as_str());
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert!(!headers.contains_key("x-file-name"));
}

#[tokio::test]
async fn only_the_exact_words_clean_and_infected_are_verdicts() {
    assert_eq!(
        verdict_of(200, r#"{"verdict":"infected"}"#).await,
        Verdict::Infected
    );
    for answer in [
        r#"{"verdict":"error"}"#,
        r#"{"verdict":"Clean"}"#,
        r#"{"verdict":true}"#,
        r#"{"status":"clean"}"#,
        r#"clean"#,
        "",
    ] {
        assert_eq!(verdict_of(200, answer).await, Verdict::Error, "{answer}");
    }
}

#[tokio::test]
async fn any_other_status_is_an_error_even_with_a_clean_answer() {
    for status in [201, 204, 302, 400, 401, 500, 503] {
        let verdict = verdict_of(status, r#"{"verdict":"clean"}"#).await;
        assert_eq!(verdict, Verdict::Error, "{status}");
    }
}

#[tokio::test]
async fn a_long_answer_is_not_a_verdict() {
    let long: &'static str =
        Box::leak(format!(r#"{{"verdict":"clean","x":"{}"}}"#, "a".repeat(5000)).into_boxed_str());
    assert_eq!(verdict_of(200, long).await, Verdict::Error);
}

#[tokio::test]
async fn a_slow_scanner_times_out_and_a_dead_one_is_an_error() {
    let (url, _) = serve(200, r#"{"verdict":"clean"}"#, Duration::from_secs(3)).await;
    let slow = scanner(&url, "1")
        .scan(AttachmentId::new(), body(&[b"x"]))
        .await;
    assert_eq!(slow, Verdict::Error);

    let dead = scanner("http://127.0.0.1:1/scan", "1");
    assert_eq!(
        dead.scan(AttachmentId::new(), body(&[b"x"])).await,
        Verdict::Error
    );
}

#[tokio::test]
async fn a_body_that_fails_midway_is_an_error() {
    let (url, _) = serve(200, r#"{"verdict":"clean"}"#, Duration::ZERO).await;
    let broken: ByteStream = Box::pin(stream::iter([
        Ok(Bytes::from_static(b"half")),
        Err(DomainError::Conflict),
    ]));

    let verdict = scanner(&url, "5").scan(AttachmentId::new(), broken).await;

    assert_eq!(verdict, Verdict::Error);
}

#[test]
fn a_scanner_needs_a_url() {
    assert!(WebhookScanner::new(&FilesConfig::default().scan).is_err());
}
