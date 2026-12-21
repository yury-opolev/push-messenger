use push_audit::{ExportSink, ExportSinkType};

use super::*;
use crate::forward::testing::{TlsEndpoint, chained_lines, serve_http};
use crate::forward::tls::{client_config, http_client};

fn arc(lines: &[String]) -> Vec<Arc<str>> {
    lines.iter().map(|line| Arc::from(line.as_str())).collect()
}

#[test]
fn a_line_becomes_a_log_record_with_the_line_as_its_body() {
    let lines = chained_lines(2);
    let chained = decode_line(&lines[1]).unwrap();

    let body = log_records(&arc(&lines));

    let resource = &body["resourceLogs"][0];
    assert_eq!(
        resource["resource"]["attributes"][0],
        json!({ "key": "service.name", "value": { "stringValue": "push-audit" } })
    );
    let records = &resource["scopeLogs"][0]["logRecords"];
    assert_eq!(records.as_array().unwrap().len(), 2);
    let expected = json!({
        "timeUnixNano": "1797757200000000000",
        "body": { "stringValue": lines[1] },
        "attributes": [
            { "key": "audit.kind", "value": { "stringValue": "opt_out.changed" } },
            { "key": "audit.record_id", "value": { "stringValue": chained.record.id.to_string() } },
            { "key": "audit.day", "value": { "stringValue": "2026-12-20" } },
            { "key": "audit.seq", "value": { "intValue": "2" } },
            { "key": "audit.hash", "value": { "stringValue": chained.hash.to_string() } },
        ],
    });
    assert_eq!(records[1], expected);
}

#[test]
fn a_line_that_cannot_be_read_is_still_sent_as_it_is() {
    let body = log_records(&[Arc::from("not json")]);

    let record = &body["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(record["body"], json!({ "stringValue": "not json" }));
    assert!(record.get("attributes").is_none());
}

async fn sink_to(
    secret: Option<&str>,
) -> (
    Otlp,
    Arc<std::sync::Mutex<Vec<crate::forward::testing::Request>>>,
) {
    let server = Arc::new(TlsEndpoint::start().await);
    let sink = ExportSink {
        kind: ExportSinkType::Otlp,
        endpoint: Some(server.url("https", "/v1/logs")),
        secret_key: secret.map(|_| "collector".to_string()),
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let client = http_client(&client_config(Some(server.ca.file())).unwrap()).unwrap();
    let sender = Otlp::new(
        client,
        &endpoint,
        secret.map(|value| Zeroizing::new(value.into())),
    );
    (sender.unwrap(), serve_http(server, |_| 200))
}

#[tokio::test]
async fn the_bearer_token_is_sent_only_when_the_sink_has_a_secret() {
    let lines = arc(&chained_lines(1));
    let (with, received_with) = sink_to(Some("collector-token")).await;
    let (without, received_without) = sink_to(None).await;

    assert_eq!(with.deliver(&lines).await, Delivery::Sent);
    assert_eq!(without.deliver(&lines).await, Delivery::Sent);

    let request = received_with.lock().unwrap()[0].clone();
    assert_eq!(
        request.header("authorization"),
        Some("Bearer collector-token")
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    let sent: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(sent, log_records(&lines));
    assert_eq!(
        received_without.lock().unwrap()[0].header("authorization"),
        None
    );
}

#[test]
fn a_secret_that_is_not_a_header_value_is_refused() {
    let sink = ExportSink {
        kind: ExportSinkType::Otlp,
        endpoint: Some("https://collector.example/v1/logs".into()),
        secret_key: Some("collector".into()),
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let client = http_client(&client_config(None).unwrap()).unwrap();

    let refused = Otlp::new(
        client,
        &endpoint,
        Some(Zeroizing::new("line\nbreak".into())),
    );

    assert!(matches!(refused, Err(ForwardError::BadSecret)));
}
