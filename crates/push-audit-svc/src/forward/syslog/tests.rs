use push_audit::{ExportSink, ExportSinkType};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

use super::*;
use crate::forward::testing::{TlsEndpoint, chained_lines};
use crate::forward::tls::client_config;

fn at() -> DateTime<Utc> {
    "2026-12-20T10:00:00Z".parse().unwrap()
}

fn syslog_to(server: &TlsEndpoint) -> Syslog {
    let sink = ExportSink {
        kind: ExportSinkType::Syslog,
        endpoint: Some(server.url("tls", "")),
        secret_key: None,
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let config = client_config(Some(server.ca.file())).unwrap();
    Syslog::new(config, &endpoint, "pod-1").unwrap()
}

fn lines(texts: &[String]) -> Vec<Arc<str>> {
    texts.iter().map(|text| Arc::from(text.as_str())).collect()
}

/// Reads until what came in holds `needle`.
async fn read_until(stream: &mut (impl AsyncReadExt + Unpin), needle: &str) -> String {
    let mut received = Vec::new();
    while !String::from_utf8_lossy(&received).contains(needle) {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the stream ended before the line came");
        received.extend_from_slice(&chunk[..read]);
    }
    String::from_utf8(received).unwrap()
}
#[test]
fn a_frame_counts_the_octets_of_an_rfc_5424_message() {
    let line = chained_lines(1).remove(0);
    let kind = decode_line(&line).unwrap().record.body.kind().as_str();

    let framed = String::from_utf8(frame(&line, "pod-1", at())).unwrap();

    let message = format!("<110>1 2026-12-20T10:00:00.000Z pod-1 push-audit - {kind} - {line}");
    assert_eq!(framed, format!("{} {message}", message.len()));
}

#[test]
fn a_hostname_that_is_not_a_token_is_sent_as_the_nil_value() {
    let line = chained_lines(1).remove(0);

    let framed = String::from_utf8(frame(&line, "has space", at())).unwrap();

    assert!(framed.contains("Z - push-audit - "), "{framed}");
}

#[test]
fn a_long_line_is_replaced_by_a_stub_that_keeps_its_identity() {
    let line = chained_lines(1).remove(0);
    let chained = decode_line(&line).unwrap();
    let long = line.replacen(&"0".repeat(64), &"0".repeat(MAX_MESSAGE + 1), 1);
    assert!(decode_line(&long).is_ok());

    let framed = String::from_utf8(frame(&long, "pod-1", at())).unwrap();

    assert!(framed.len() < 1_000, "{}", framed.len());
    assert!(
        framed.contains(&format!("\"id\":\"{}\"", chained.record.id)),
        "{framed}"
    );
    assert!(
        framed.contains(&format!("\"hash\":\"{}\"", chained.hash)),
        "{framed}"
    );
    assert!(framed.contains("\"truncated\":true"), "{framed}");
    assert!(
        framed.contains(chained.record.body.kind().as_str()),
        "{framed}"
    );
}

#[test]
fn a_long_line_that_cannot_be_read_is_a_bare_stub() {
    let framed = String::from_utf8(frame(&"x".repeat(MAX_MESSAGE + 1), "pod-1", at())).unwrap();

    assert!(framed.ends_with("- - {\"truncated\":true}"), "{framed}");
}

#[tokio::test]
async fn the_lines_arrive_as_frames_over_tls() {
    let server = TlsEndpoint::start().await;
    let syslog = syslog_to(&server);
    let texts = chained_lines(2);
    let batch = lines(&texts);

    let (delivery, mut stream) = tokio::join!(syslog.deliver(&batch), async {
        server.accept().await.unwrap()
    });

    assert_eq!(delivery, Delivery::Sent);
    let received = read_until(&mut stream, &texts[1]).await;
    assert!(received.contains(&texts[0]), "{received}");
    assert!(
        received.starts_with(&format!("{} <110>1 ", received.split(' ').next().unwrap())),
        "{received}"
    );
}
#[tokio::test]
async fn a_server_that_closes_the_connection_is_met_with_a_new_one() {
    let server = TlsEndpoint::start().await;
    let syslog = syslog_to(&server);
    let first = lines(&chained_lines(1));
    let (delivery, mut stream) = tokio::join!(syslog.deliver(&first), async {
        server.accept().await.unwrap()
    });
    assert_eq!(delivery, Delivery::Sent);
    stream.shutdown().await.unwrap();
    drop(stream);
    while syslog.is_connected().await {
        tokio::task::yield_now().await;
    }
    let second = chained_lines(2).split_off(1);
    let batch = lines(&second);

    let (delivery, mut stream) = tokio::join!(syslog.deliver(&batch), async {
        server.accept().await.unwrap()
    });

    assert_eq!(delivery, Delivery::Sent);
    let received = read_until(&mut stream, &second[0]).await;
    assert!(received.contains(&second[0]), "{received}");
}

#[tokio::test]
async fn a_server_without_tls_gets_no_line_and_the_batch_is_tried_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        let _ = timeout(
            Duration::from_millis(500),
            stream.read_to_end(&mut received),
        )
        .await;
        received
    });
    let tls = TlsEndpoint::start().await;
    let sink = ExportSink {
        kind: ExportSinkType::Syslog,
        endpoint: Some(format!("tls://localhost:{port}")),
        secret_key: None,
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let config = client_config(Some(tls.ca.file())).unwrap();
    let syslog = Syslog::new(config, &endpoint, "pod-1").unwrap();
    let texts = chained_lines(1);

    let delivery = syslog.deliver(&lines(&texts)).await;

    assert_eq!(delivery, Delivery::Retry);
    let received = String::from_utf8_lossy(&seen.await.unwrap()).to_string();
    assert!(
        !received.contains(&texts[0]) && !received.contains("push-audit"),
        "{received}"
    );
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_means_another_attempt() {
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let tls = TlsEndpoint::start().await;
    let sink = ExportSink {
        kind: ExportSinkType::Syslog,
        endpoint: Some(format!("tls://localhost:{port}")),
        secret_key: None,
    };
    let endpoint = Endpoint::parse(&sink).unwrap();
    let config = client_config(Some(tls.ca.file())).unwrap();
    let syslog = Syslog::new(config, &endpoint, "pod-1").unwrap();

    assert_eq!(
        syslog.deliver(&lines(&chained_lines(1))).await,
        Delivery::Retry
    );
}
