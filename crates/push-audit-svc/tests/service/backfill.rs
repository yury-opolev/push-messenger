//! The records of the one-time backfill, made by the service, drained into the archive and
//! exported by conversation, from the hot store and from the archive.

use chrono::{TimeDelta, Utc};
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit::{Assurance, AuditConfig, ExpectedRange, Hash, verify_days};
use push_domain::audit::{AuditSettings, AuditTx, BackfillStep};
use push_domain::{
    ClientMsgId, ConversationId, DeviceId, InMemoryStore, Messaging, NoopNotifier, SendText, Store,
    SystemClock, Tx, UserId,
};

use crate::agent_chain::{archived, exports, query};
use crate::common::{day, finalized};

/// Messages stored before audit, then a backfill with audit on: every queued record, and the
/// conversation they are about.
async fn backfilled() -> (Vec<AuditRecord>, ConversationId) {
    let store = InMemoryStore::new();
    let plain = Messaging::new(store.clone(), SystemClock, NoopNotifier);
    let (alice, bob, device) = (UserId::new(), UserId::new(), DeviceId::new());
    for user in [alice, bob] {
        plain.register_user(user).await.unwrap();
    }
    plain.register_device(device, alice).await.unwrap();
    plain.contact_request(alice, bob).await.unwrap();
    plain.contact_accept(bob, alice).await.unwrap();
    let chat = plain.open_direct(alice, bob).await.unwrap();
    for body in ["before one", "before two"] {
        let text = SendText {
            sender: alice,
            device,
            conversation: chat,
            client_msg_id: ClientMsgId::new(),
            body: body.as_bytes().to_vec(),
            client_ts: None,
        };
        plain.send_text(text).await.unwrap();
    }
    let config = AuditConfig {
        enabled: true,
        backfill: true,
        ..AuditConfig::default()
    };
    let mut tx = store.begin().await.unwrap();
    tx.set_audit_heartbeat(Some(Utc::now() + TimeDelta::seconds(600)));
    tx.commit().await.unwrap();
    let audited = plain.with_audit(AuditSettings::new(config));
    // A live message records the conversation and tells its members, which the backfill needs.
    let live = SendText {
        client_msg_id: ClientMsgId::new(),
        body: b"live".to_vec(),
        sender: alice,
        device,
        conversation: chat,
        client_ts: None,
    };
    audited.send_text(live).await.unwrap();
    while let BackfillStep::Moved(_) = audited.backfill_batch(200).await.unwrap() {}
    let mut tx = store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    (rows.into_iter().map(|row| row.record).collect(), chat)
}

#[tokio::test]
async fn backfill_records_drain_into_one_verifiable_chain_and_export_by_conversation() {
    let (records, chat) = backfilled().await;
    let memory = archived(&records).await;

    let (lines, exported) = exports(&memory, &query(Some(chat.0), None)).await;

    let kinds: Vec<_> = exported.iter().map(|record| record.body.kind()).collect();
    let message = RecordKind::MessageBackfilled;
    assert_eq!(kinds.iter().filter(|kind| **kind == message).count(), 2);
    assert!(kinds.contains(&RecordKind::ConversationBackfilled));
    let bodies: Vec<_> = exported
        .iter()
        .filter_map(|record| match &record.body {
            Body::Plain(Payload::MessageBackfilled(sent)) => sent.body.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(bodies, ["before one", "before two"]);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("\"kind\":\"message.backfilled\""))
    );

    let mut ledger = memory.ledger.clone();
    let days = finalized(
        &memory.stores,
        &mut ledger,
        day("2026-01-01"),
        day("2026-01-01"),
    )
    .await;
    let range = ExpectedRange {
        shard: 0,
        from_day: day("2026-01-01"),
        to_day: day("2026-01-01"),
        genesis: Hash::ZERO,
        anchor: Some(days[0].manifest.hash()),
    };
    let verification = verify_days(&range, &days);
    assert_eq!(verification.problems, []);
    assert_eq!(verification.assurance, Assurance::Complete);
    assert_eq!(verification.records, records.len() as u64);
}
