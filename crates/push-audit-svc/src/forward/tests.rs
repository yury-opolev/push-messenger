use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use push_audit::ChainedLine;

use super::*;

fn sink(kind: ExportSinkType, endpoint: &str, secret_key: Option<&str>) -> ExportSink {
    ExportSink {
        kind,
        endpoint: Some(endpoint.to_string()),
        secret_key: secret_key.map(str::to_string),
    }
}

fn lookup(variables: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let variables: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    move |name| variables.get(name).cloned()
}

#[tokio::test]
async fn without_sinks_nothing_starts_and_an_offer_does_nothing() {
    let forwarders = open(&[], &lookup(&[]), &CancellationToken::new()).unwrap();

    forwarders.offer(&[ChainedLine {
        seq: 1,
        hash: push_audit::Hash::ZERO,
        text: "line".into(),
    }]);

    assert!(forwarders.is_empty());
    assert_eq!(forwarders.render(), "");
}

#[tokio::test]
async fn a_secret_key_needs_its_variable() {
    let sinks = [sink(
        ExportSinkType::Webhook,
        "https://siem.example/in",
        Some("siem"),
    )];

    let missing = start(
        &sinks,
        &ForwardEnv::from_lookup(&lookup(&[]), 1),
        &CancellationToken::new(),
    );
    let empty = open(
        &sinks,
        &lookup(&[("PUSH_AUDIT_FORWARD_SECRET_0", "")]),
        &CancellationToken::new(),
    );
    let set = open(
        &sinks,
        &lookup(&[("PUSH_AUDIT_FORWARD_SECRET_0", "secret")]),
        &CancellationToken::new(),
    );

    assert!(matches!(
        missing,
        Err(ForwardError::MissingSecret { index: 0 })
    ));
    assert!(matches!(
        empty,
        Err(ForwardError::MissingSecret { index: 0 })
    ));
    assert_eq!(set.unwrap().lanes().len(), 1);
}

#[tokio::test]
async fn a_webhook_without_a_secret_key_does_not_start() {
    let sinks = [sink(
        ExportSinkType::Webhook,
        "https://siem.example/in",
        None,
    )];

    let started = open(
        &sinks,
        &lookup(&[("PUSH_AUDIT_FORWARD_SECRET_0", "secret")]),
        &CancellationToken::new(),
    );

    assert!(matches!(
        started,
        Err(ForwardError::MissingSecret { index: 0 })
    ));
}

#[tokio::test]
async fn a_plain_endpoint_does_not_start() {
    let sinks = [sink(
        ExportSinkType::Otlp,
        "http://collector.example/v1/logs",
        None,
    )];

    let started = open(&sinks, &lookup(&[]), &CancellationToken::new());

    assert!(matches!(started, Err(ForwardError::Endpoint("otlp"))));
}

#[tokio::test]
async fn all_three_kinds_start_with_names_for_the_metrics() {
    let sinks = [
        sink(ExportSinkType::Syslog, "tls://syslog.example:6514", None),
        sink(
            ExportSinkType::Otlp,
            "https://collector.example/v1/logs",
            Some("collector"),
        ),
        sink(
            ExportSinkType::Webhook,
            "https://siem.example/in",
            Some("siem"),
        ),
    ];
    let variables = [
        ("PUSH_AUDIT_FORWARD_SECRET_1", "token"),
        ("PUSH_AUDIT_FORWARD_SECRET_2", "secret"),
    ];

    let forwarders = open(&sinks, &lookup(&variables), &CancellationToken::new()).unwrap();

    let page = forwarders.render();
    for name in ["syslog-0", "otlp-1", "webhook-2"] {
        assert!(
            page.contains(&format!(
                "push_audit_forward_sent_total{{sink=\"{name}\"}} 0"
            )),
            "{page}"
        );
    }
}

#[test]
fn the_debug_output_of_the_environment_hides_the_secrets() {
    let variables = [("PUSH_AUDIT_FORWARD_SECRET_0", "very-secret")];

    let debug = format!("{:?}", ForwardEnv::from_lookup(&lookup(&variables), 1));

    assert!(
        !debug.contains("very-secret") && debug.contains("secrets_set: 1"),
        "{debug}"
    );
}

struct Recording(Mutex<Vec<String>>);

#[async_trait]
impl Transport for Recording {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery {
        self.0
            .lock()
            .unwrap()
            .extend(lines.iter().map(|line| line.to_string()));
        Delivery::Sent
    }
}

#[tokio::test(start_paused = true)]
async fn every_sink_gets_each_line_as_it_was_offered() {
    let first = Arc::new(Recording(Mutex::new(Vec::new())));
    let second = Arc::new(Recording(Mutex::new(Vec::new())));
    let transports: Vec<(String, Arc<dyn Transport>)> = vec![
        ("a-0".into(), first.clone()),
        ("b-1".into(), second.clone()),
    ];
    let forwarders = Forwarders::of(transports, &CancellationToken::new());
    let lines: Vec<ChainedLine> = crate::forward::testing::chained_lines(3)
        .into_iter()
        .zip(1..)
        .map(|(text, seq)| ChainedLine {
            seq,
            hash: push_audit::Hash::ZERO,
            text,
        })
        .collect();

    forwarders.offer(&lines);
    tokio::time::sleep(Duration::from_secs(3)).await;

    let expected: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
    assert_eq!(*first.0.lock().unwrap(), expected);
    assert_eq!(*second.0.lock().unwrap(), expected);
}
