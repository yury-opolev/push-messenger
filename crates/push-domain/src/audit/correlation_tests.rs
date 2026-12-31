//! The correlation ids of a send reach its `message.sent` record and nothing else.

use push_audit::record::{AuditRecord, Correlation, RecordKind};
use push_audit::{AuditConfig, EventFamily};
use uuid::Uuid;

use super::{AuditSettings, AuditTx};
use crate::correlation::SendCorrelation;
use crate::ids::{ClientMsgId, DeviceId};
use crate::model::ContentType;
use crate::send::SendMessage;
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};

fn config(enabled: bool) -> AuditConfig {
    AuditConfig {
        enabled,
        include: vec![EventFamily::Messages],
        ..AuditConfig::default()
    }
}

/// Sends one message in a new direct chat, with `correlation`, and returns the records
/// queued for it.
async fn sent(enabled: bool, correlation: Option<SendCorrelation>) -> Vec<AuditRecord> {
    let svc: TestService = service().0.with_audit(AuditSettings::new(config(enabled)));
    let (alice, bob) = (user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    let conversation = svc.open_direct(alice, bob).await.unwrap();
    let device = DeviceId::new();
    svc.register_device(device, alice).await.unwrap();
    let message = SendMessage {
        sender: alice,
        device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        content_type: ContentType::Text,
        body: b"hello".to_vec(),
        client_ts: None,
        attachments: Vec::new(),
        files_allowed: true,
        correlation,
        approvals_off: None,
    };
    svc.send_message(message).await.unwrap();
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 100).await.unwrap();
    tx.rollback().await.unwrap();
    rows.into_iter()
        .map(|row| row.record)
        .filter(|record| record.body.kind() == RecordKind::MessageSent)
        .collect()
}

#[tokio::test]
async fn a_correlated_send_records_its_ids() {
    let ids = SendCorrelation {
        correlation_id: Uuid::now_v7(),
        turn_id: Some(Uuid::now_v7()),
        trigger_message_id: Some(Uuid::now_v7()),
    };

    let records = sent(true, Some(ids.clone())).await;

    let expected = Correlation {
        correlation_id: ids.correlation_id,
        turn_id: ids.turn_id,
        trigger_message_id: ids.trigger_message_id,
    };
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].correlation, Some(expected));
}

#[tokio::test]
async fn an_uncorrelated_send_records_no_correlation() {
    let records = sent(true, None).await;

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].correlation, None);
}

#[tokio::test]
async fn a_correlated_send_with_audit_off_records_nothing() {
    let ids = SendCorrelation {
        correlation_id: Uuid::now_v7(),
        turn_id: None,
        trigger_message_id: None,
    };

    assert!(sent(false, Some(ids)).await.is_empty());
}
