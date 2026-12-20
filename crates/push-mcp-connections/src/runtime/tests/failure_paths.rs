use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_request(stream: &mut tokio::net::TcpStream) {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(stream.read_u8().await.unwrap());
        assert!(bytes.len() <= 8192);
    }
}

#[tokio::test]
async fn verified_identity_authenticates_the_issued_access_token_hash() {
    use base64::Engine;
    use sha2::Digest;
    let digest = sha2::Sha512::digest(b"UPSTREAM_SECRET");
    let correct = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&digest[..32]);
    for valid in [true, false] {
        let server = server().await;
        server.fake.id_tokens.store(true, Ordering::SeqCst);
        *lock(&server.fake.access_hash) = Some(if valid {
            correct.clone()
        } else {
            "wrong-hash".into()
        });
        let store = Arc::new(MemoryStore::default());
        let manager = manager(&server.fake, store.clone()).await;
        let result = manager.action("notes", Action::SignIn).await;
        if valid {
            result.unwrap();
            assert_eq!(
                manager.statuses()[0].account.as_deref(),
                Some("verified-account")
            );
        } else {
            assert_eq!(result.unwrap_err(), "access token hash mismatch");
            assert!(lock(&store.values).is_empty());
        }
        manager.shutdown();
    }
}

#[tokio::test]
async fn failed_signout_keeps_only_the_safe_failure_reason_and_remains_revoked() {
    for (error, expected) in [
        (
            "OS secure store deletion failed",
            "OS secure store deletion failed",
        ),
        (
            "SYNTHETIC_SECRET",
            "OS secure store could not clear credential",
        ),
    ] {
        let server = server().await;
        let store = Arc::new(MemoryStore::default());
        let manager = manager(&server.fake, store.clone()).await;
        manager.action("notes", Action::SignIn).await.unwrap();
        *lock(&store.clear_error) = Some(error);
        assert!(manager.action("notes", Action::SignOut).await.is_err());
        let status = &manager.statuses()[0];
        assert_eq!(status.state, State::SignedOut);
        assert_eq!(status.error.as_deref(), Some(expected));
        assert!(!lock(&manager.connections["notes"].session).revoking);
        manager.shutdown();
    }
}

#[tokio::test]
async fn signout_reports_a_closed_storage_worker_without_claiming_durable_deletion() {
    let server = server().await;
    let manager = manager(&server.fake, Arc::default()).await;
    manager.shutdown();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !manager.connections["notes"].writes.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        manager.action("notes", Action::SignOut).await.unwrap_err(),
        "secure store worker unavailable"
    );
    assert_eq!(manager.statuses()[0].state, State::SignedOut);
}

#[tokio::test]
async fn refused_transport_is_not_reported_as_a_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_request(&mut stream).await;
        stream.write_all(b"NOT-HTTP\r\n\r\n").await.unwrap();
        stream.shutdown().await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let result = http::send(
        diagnostics::Stage::Discovery,
        client.get(format!("http://{address}")),
        Duration::from_secs(2),
        "transport",
        "deadline",
    )
    .await;
    assert_eq!(result.unwrap_err(), "transport");
    task.await.unwrap();
}

#[tokio::test]
async fn body_errors_distinguish_read_deadlines_from_truncated_responses() {
    for stalled in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nX")
                .await
                .unwrap();
            if stalled {
                Some(stream)
            } else {
                stream.shutdown().await.unwrap();
                None
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        let held = task.await.unwrap();
        let error = response.bytes().await.unwrap_err();
        assert_eq!(
            http::chunk_error(error),
            if stalled {
                "MCP stream idle"
            } else {
                "MCP stream failed"
            }
        );
        drop(held);
    }
}

#[tokio::test]
async fn stream_diagnostics_distinguish_idle_body_and_outer_lifetime_deadlines() {
    for (error, expected) in [("MCP stream idle", true), ("invalid MCP stream", false)] {
        let result = Ok(Err(error.to_owned()));
        assert_eq!(
            http::stream_elapsed(tokio::time::Instant::now(), &result).timed_out,
            Some(expected)
        );
    }
    let started = tokio::time::Instant::now();
    let result =
        tokio::time::timeout(Duration::ZERO, std::future::pending::<Result<(), String>>()).await;
    let detail = http::stream_elapsed(started, &result);
    assert_eq!(detail.timed_out, Some(true));
    assert!(detail.elapsed_ms.is_some());
}

#[test]
fn copied_records_reject_wrong_identity_or_fields_from_another_stage() {
    let record = diagnostics::Record {
        timestamp: 1,
        identity: diagnostics::Attempt {
            connection: diagnostics::connection_hash("notes"),
            epoch: 1,
            attempt: uuid::Uuid::new_v4(),
        },
        stage: diagnostics::Stage::Cleanup,
        outcome: diagnostics::Outcome::Ok,
        detail: diagnostics::Details::default(),
    };
    assert!(record.valid());
    for identity in ["f".repeat(63), "g".repeat(64)] {
        let mut changed = record.clone();
        changed.identity.connection = identity;
        assert!(!changed.valid());
    }
    let mut changed = record;
    changed.detail.http_status = Some(401);
    assert!(!changed.valid());
}

#[test]
fn irrelevant_typed_fields_are_not_emitted_as_valid_stage_records() {
    let subscriber = diagnostic_events::Events::default();
    let records = subscriber.records.clone();
    tracing::subscriber::with_default(subscriber, || {
        diagnostics::emit(
            diagnostics::Stage::Cleanup,
            diagnostics::Outcome::Ok,
            diagnostics::Details::default(),
        );
        diagnostics::emit(
            diagnostics::Stage::Cleanup,
            diagnostics::Outcome::Failed,
            diagnostics::Details {
                http_status: Some(401),
                ..diagnostics::Details::default()
            },
        );
    });
    assert_eq!(lock(&records).len(), 1);
}
