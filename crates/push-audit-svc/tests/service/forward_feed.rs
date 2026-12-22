//! The forwarding feed: the archive offers each staged line to the forwarding sinks, byte
//! for byte, and never waits for them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use push_audit::record::system::ConversationRenamed;
use push_audit::record::{Body, Payload, Timestamp};
use push_audit_svc::archive::Queued;
use push_audit_svc::erasure::{MemoryKeys, Sealer};
use push_audit_svc::forward::{Delivery, FLUSH_LIMIT, Forwarders, Transport};
use push_blob::keys::LocalKeyWrapper;

use crate::common::{memory, queued, record, resume, staged_lines};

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

struct Silent;

#[async_trait]
impl Transport for Silent {
    async fn deliver(&self, _: &[Arc<str>]) -> Delivery {
        std::future::pending().await
    }
}

fn forwarders(transport: Arc<dyn Transport>) -> Forwarders {
    Forwarders::of(vec![("webhook-0".to_string(), transport)])
}

#[tokio::test]
async fn a_forwarded_line_is_the_staged_line_whether_it_has_a_body_or_is_sealed() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let now = Timestamp(chrono::Utc::now());
    let recording = Arc::new(Recording(Mutex::new(Vec::new())));
    let sinks = forwarders(recording.clone());
    let keys = Arc::new(MemoryKeys::new(Arc::new(LocalKeyWrapper::from_keys(
        [9; 32], None,
    ))));
    let archive = resume(&memory.stores, &mut ledger, &now.day().to_string(), 1).await;
    let mut archive = archive
        .with_sealer(Sealer::new(keys))
        .with_forwarders(sinks.clone());
    let mut renamed = record(1);
    renamed.body = Body::Plain(Payload::ConversationRenamed(ConversationRenamed {
        title: Some("secret plans".to_string()),
    }));
    let mut batch = vec![Queued {
        id: 1,
        record: renamed,
    }];
    batch.extend(queued(2..4));

    archive.append(batch, now).await.unwrap();
    sinks.finish().await;

    let staged = staged_lines(&memory.stores).await.unwrap();
    assert_eq!(staged.len(), 3);
    assert_eq!(*recording.0.lock().unwrap(), staged);
    assert!(staged[0].contains("\"sealed\"") && !staged[0].contains("secret plans"));
}

#[tokio::test(start_paused = true)]
async fn a_sink_that_never_answers_does_not_hold_back_the_batch() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let now = Timestamp(chrono::Utc::now());
    let archive = resume(&memory.stores, &mut ledger, &now.day().to_string(), 1).await;
    let sinks = forwarders(Arc::new(Silent));
    let mut archive = archive.with_forwarders(sinks.clone());

    let appended = tokio::time::timeout(Duration::from_secs(5), archive.append(queued(1..4), now))
        .await
        .expect("the archive does not wait for a forwarding sink");

    assert_eq!(appended.unwrap().unwrap().outbox, [1, 2, 3]);
    assert_eq!(staged_lines(&memory.stores).await.unwrap().len(), 3);
    let ended = tokio::time::timeout(FLUSH_LIMIT + Duration::from_secs(2), sinks.finish()).await;
    assert!(ended.is_ok(), "finish is bounded");
    assert_eq!(sinks.lanes()[0].stats().dropped(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_lines_still_queued_when_the_drain_stops_are_sent_by_finish() {
    let recording = Arc::new(Recording(Mutex::new(Vec::new())));
    let sinks = forwarders(recording.clone());
    let lines: Vec<Arc<str>> = (0..5).map(|n| Arc::from(format!("line {n}"))).collect();

    sinks.lanes()[0].offer(&lines);
    sinks.finish().await;

    assert_eq!(recording.0.lock().unwrap().len(), 5);
    assert_eq!(sinks.lanes()[0].stats().sent(), 5);
}
