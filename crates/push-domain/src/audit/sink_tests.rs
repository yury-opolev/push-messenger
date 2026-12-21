//! The bound of the outbox and `onSinkFailure: failClosed`, through the service with the
//! memory store.

use chrono::TimeDelta;
use push_audit::record::RecordKind;
use push_audit::{AuditConfig, EventFamily, Scope, SinkFailure};

use super::{AuditSettings, AuditTx};
use crate::error::DomainError;
use crate::ids::{ClientMsgId, ConversationId, DeviceId, UserId};
use crate::send::SendText;
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};

fn config(on_sink_failure: SinkFailure, max_records: i64) -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        include: vec![EventFamily::Messages],
        on_sink_failure,
        ..AuditConfig::default()
    };
    config.retention.days = Some(10);
    config.buffer.max_records = max_records;
    config
}

/// A recorded direct chat and its sender's device. Opening it queues a
/// `recording.changed` record, one of the trail's own, which does not count.
async fn chat(config: AuditConfig) -> (TestService, UserId, DeviceId, ConversationId) {
    let svc = service().0.with_audit(AuditSettings::new(config));
    let (alice, bob) = (user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    let chat = svc.open_direct(alice, bob).await.unwrap();
    let device = DeviceId::new();
    svc.register_device(device, alice).await.unwrap();
    (svc, alice, device, chat)
}

async fn send(
    svc: &TestService,
    (sender, device): (UserId, DeviceId),
    conversation: ConversationId,
) -> Result<(), DomainError> {
    let text = SendText {
        sender,
        device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        body: b"hello".to_vec(),
        client_ts: None,
    };
    svc.send_text(text).await.map(drop)
}

/// The kinds queued, and the records refused.
async fn outbox(svc: &TestService) -> (Vec<RecordKind>, u64) {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    let refused = tx.audit_refused();
    tx.rollback().await.unwrap();
    (
        rows.iter().map(|row| row.record.body.kind()).collect(),
        refused,
    )
}

/// A heartbeat that holds until `ahead` from now, by the store's clock: the real one.
async fn heartbeat(svc: &TestService, ahead: TimeDelta) {
    let mut tx = svc.store.begin().await.unwrap();
    tx.set_audit_heartbeat(Some(chrono::Utc::now() + ahead));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn over_the_bound_records_are_refused_and_counted_while_messages_still_flow() {
    let (svc, alice, device, chat) = chat(config(SinkFailure::Buffer, 1)).await;

    send(&svc, (alice, device), chat).await.unwrap();
    send(&svc, (alice, device), chat).await.unwrap();
    send(&svc, (alice, device), chat).await.unwrap();

    let kinds = vec![RecordKind::RecordingChanged, RecordKind::MessageSent];
    assert_eq!(outbox(&svc).await, (kinds, 2));
}

#[tokio::test]
async fn fail_closed_refuses_a_send_until_the_heartbeat_holds() {
    let (svc, alice, device, chat) = chat(config(SinkFailure::FailClosed, 10)).await;

    let never = send(&svc, (alice, device), chat).await;
    heartbeat(&svc, TimeDelta::seconds(-1)).await;
    let stale = send(&svc, (alice, device), chat).await;
    heartbeat(&svc, TimeDelta::seconds(60)).await;
    let healthy = send(&svc, (alice, device), chat).await;

    assert_eq!(never, Err(DomainError::AuditUnavailable));
    assert_eq!(stale, Err(DomainError::AuditUnavailable));
    assert_eq!(healthy, Ok(()));
    let kinds = vec![RecordKind::RecordingChanged, RecordKind::MessageSent];
    assert_eq!(outbox(&svc).await, (kinds, 0));
}

#[tokio::test]
async fn fail_closed_refuses_a_send_over_the_bound_and_counts_nothing() {
    let (svc, alice, device, chat) = chat(config(SinkFailure::FailClosed, 1)).await;
    heartbeat(&svc, TimeDelta::seconds(60)).await;

    send(&svc, (alice, device), chat).await.unwrap();
    let full = send(&svc, (alice, device), chat).await;

    assert_eq!(full, Err(DomainError::AuditUnavailable));
    let kinds = vec![RecordKind::RecordingChanged, RecordKind::MessageSent];
    assert_eq!(outbox(&svc).await, (kinds, 0));
}

#[tokio::test]
async fn fail_closed_checks_the_sink_even_when_sends_are_not_included() {
    let config = AuditConfig {
        include: vec![EventFamily::Edits],
        ..config(SinkFailure::FailClosed, 1)
    };
    let (svc, alice, device, chat) = chat(config).await;

    let stale = send(&svc, (alice, device), chat).await;
    heartbeat(&svc, TimeDelta::seconds(60)).await;

    assert_eq!(stale, Err(DomainError::AuditUnavailable));
    assert_eq!(send(&svc, (alice, device), chat).await, Ok(()));
    assert_eq!(outbox(&svc).await, (vec![RecordKind::RecordingChanged], 0));
}

#[tokio::test]
async fn fail_closed_lets_a_conversation_that_is_not_recorded_send() {
    let config = AuditConfig {
        scope: Scope::Agents,
        ..config(SinkFailure::FailClosed, 10)
    };
    let (svc, alice, device, chat) = chat(config).await;

    send(&svc, (alice, device), chat).await.unwrap();

    assert_eq!(outbox(&svc).await, (Vec::new(), 0));
}
