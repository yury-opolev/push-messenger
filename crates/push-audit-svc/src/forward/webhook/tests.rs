use push_audit::{ExportSink, ExportSinkType};

use super::*;
use crate::forward::testing::{Request, TlsEndpoint, serve_http};
use crate::forward::tls::{client_config, http_client};
use std::sync::Mutex;

fn lines(texts: &[&str]) -> Vec<Arc<str>> {
    texts.iter().map(|text| Arc::from(*text)).collect()
}

async fn webhook_to(
    answer: impl Fn(&Request) -> u16 + Send + Sync + 'static,
) -> (Webhook, Arc<Mutex<Vec<Request>>>) {
    let server = Arc::new(TlsEndpoint::start().await);
    let sink = ExportSink {
        kind: ExportSinkType::Webhook,
        endpoint: Some(server.url("https", "/ingest/secret-path")),
        secret_key: Some("siem".into()),
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let config = client_config(Some(server.ca.file())).unwrap();
    let client = http_client(&config).unwrap();
    let webhook = Webhook::new(client, &endpoint, Zeroizing::new("shared-secret".into()));
    (webhook, serve_http(server, answer))
}

#[test]
fn the_signature_follows_the_hmac_sha256_test_vector() {
    // RFC 4231, test case 2.
    let expected = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
    assert_eq!(hmac_hex(b"Jefe", b"what do ya want for nothing?"), expected);
    assert_eq!(
        sign(b"Jefe", 1_700_000_000, b"body"),
        format!("v1={}", hmac_hex(b"Jefe", b"1700000000.body"))
    );
}

#[tokio::test]
async fn the_body_is_the_lines_joined_and_the_signature_verifies() {
    let (webhook, received) = webhook_to(|_| 200).await;

    let delivery = webhook.deliver(&lines(&["{\"a\":1}", "{\"b\":2}"])).await;

    assert_eq!(delivery, Delivery::Sent);
    let request = received.lock().unwrap()[0].clone();
    assert_eq!(request.body, b"{\"a\":1}\n{\"b\":2}");
    assert_eq!(request.header("content-type"), Some("application/x-ndjson"));
    let timestamp: i64 = request.header(TIMESTAMP_HEADER).unwrap().parse().unwrap();
    let expected = sign(b"shared-secret", timestamp, &request.body);
    assert_eq!(request.header(SIGNATURE_HEADER), Some(expected.as_str()));
}

#[tokio::test]
async fn the_answers_decide_whether_a_batch_is_kept_or_tried_again() {
    for (status, expected) in [
        (500, Delivery::Retry),
        (429, Delivery::Retry),
        (400, Delivery::Rejected),
        (302, Delivery::Retry),
    ] {
        let (webhook, received) = webhook_to(move |_| status).await;

        let delivery = webhook.deliver(&lines(&["line"])).await;

        assert_eq!(delivery, expected, "{status}");
        assert_eq!(
            received.lock().unwrap().len(),
            1,
            "{status}: no second request"
        );
    }
}

#[tokio::test]
async fn a_server_the_client_does_not_trust_gets_nothing() {
    let server = Arc::new(TlsEndpoint::start().await);
    let sink = ExportSink {
        kind: ExportSinkType::Webhook,
        endpoint: Some(server.url("https", "/ingest")),
        secret_key: None,
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let client = http_client(&client_config(None).unwrap()).unwrap();
    let webhook = Webhook::new(client, &endpoint, Zeroizing::new("shared-secret".into()));
    let received = serve_http(server, |_| 200);

    let delivery = webhook.deliver(&lines(&["line"])).await;

    assert_eq!(delivery, Delivery::Retry);
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn the_debug_output_hides_the_secret() {
    let sink = ExportSink {
        kind: ExportSinkType::Webhook,
        endpoint: Some("https://siem.example/ingest".into()),
        secret_key: Some("siem".into()),
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let client = http_client(&client_config(None).unwrap()).unwrap();

    let webhook = Webhook::new(client, &endpoint, Zeroizing::new("shared-secret".into()));

    let debug = format!("{webhook:?}");
    assert!(
        debug.contains("[set]") && !debug.contains("shared-secret"),
        "{debug}"
    );
}
