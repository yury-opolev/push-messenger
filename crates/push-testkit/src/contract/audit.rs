//! The audit tables: the outbox, the opt-outs and the recording state of conversations.

use chrono::TimeDelta;
use push_audit::record::chat::{ContentType, MessageSent};
use push_audit::record::{Actor, AuditRecord, Body, Payload, Timestamp};
use push_domain::audit::{
    AgentVersions, AuditMember, AuditRun, AuditTx, OptOutChange, RecordedMessage, RecordingState,
};
use push_domain::{AgentOwnerTx, ComputerId, ConversationId, MessageId, Store, Tx, UserId};
use uuid::Uuid;

use super::{add_users, conversation, start, store_with};
use crate::{Backend, Case, case_list};

/// A message record of `conversation` by a person, with `body`.
fn record(conversation: ConversationId, body: &str) -> AuditRecord {
    AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: Timestamp(start() + TimeDelta::microseconds(1)),
        client_ts: None,
        actor: Actor::person(Uuid::now_v7()),
        conversation_id: Some(conversation.0),
        members_at_time: None,
        correlation: None,
        config_version: "v1".into(),
        policy_version: None,
        body: Body::Plain(Payload::MessageSent(MessageSent {
            message_id: Uuid::now_v7(),
            client_msg_id: None,
            content_type: ContentType::Text,
            body: Some(body.into()),
            answer: None,
            attachments: Vec::new(),
        })),
    }
}

fn opt_out(user: UserId, opted_out: bool) -> OptOutChange {
    OptOutChange {
        user,
        opted_out,
        changed_by: user,
        at: start(),
    }
}

async fn queued_records_are_read_back_in_order<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let chat = ConversationId::new();
    let (first, second) = (record(chat, "one"), record(chat, "two"));
    let mut tx = store.begin().await.unwrap();
    assert!(tx.queue_audit_record(&first, None).await.unwrap());
    assert!(tx.queue_audit_record(&second, None).await.unwrap());
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 10).await.unwrap();
    let records: Vec<&AuditRecord> = rows.iter().map(|row| &row.record).collect();
    assert_eq!(records, [&first, &second]);
    assert!(rows[0].id < rows[1].id);
    let after_first = tx.audit_outbox(rows[0].id, 10).await.unwrap();
    assert_eq!(after_first.len(), 1);
    assert_eq!(after_first[0].record, second);
    assert_eq!(tx.audit_outbox(0, 1).await.unwrap().len(), 1);
    tx.rollback().await.unwrap();
}

async fn a_rolled_back_change_drops_its_record<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let mut tx = store.begin().await.unwrap();
    tx.queue_audit_record(&record(ConversationId::new(), "gone"), Some(1))
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert!(tx.audit_outbox(0, 10).await.unwrap().is_empty());
    tx.rollback().await.unwrap();
}

async fn a_full_outbox_refuses_counted_records_and_the_sink_starts_unhealthy<B: Backend>(
    backend: &B,
) {
    let store = backend.store().await;
    let chat = ConversationId::new();
    let mut tx = store.begin().await.unwrap();
    assert!(!tx.audit_sink_admits(1).await.unwrap());
    assert!(
        tx.queue_audit_record(&record(chat, "rolled back"), Some(1))
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert!(
        tx.queue_audit_record(&record(chat, "kept"), Some(1))
            .await
            .unwrap()
    );
    assert!(
        !tx.queue_audit_record(&record(chat, "refused"), Some(1))
            .await
            .unwrap()
    );
    assert!(
        tx.queue_audit_record(&record(chat, "own"), None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    assert!(
        !tx.queue_audit_record(&record(chat, "refused too"), Some(1))
            .await
            .unwrap()
    );
    assert_eq!(tx.audit_outbox(0, 10).await.unwrap().len(), 2);
    assert!(
        tx.queue_audit_record(&record(chat, "room"), Some(32))
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
}

async fn the_current_settings_change_once_for_each_new_version<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let mut tx = store.begin().await.unwrap();
    let first = tx.register_audit_config("a", "{}").await.unwrap();
    let again = tx.register_audit_config("a", "{}").await.unwrap();
    let changed = tx.register_audit_config("b", "{}").await.unwrap();
    let back = tx.register_audit_config("a", "{}").await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(first, Some(None));
    assert_eq!(again, None);
    assert_eq!(changed, Some(Some("a".to_string())));
    assert_eq!(back, Some(Some("b".to_string())));
}

async fn members_report_their_owner_and_latest_opt_out<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (person, owner, agent) = (UserId::new(), UserId::new(), UserId::new());
    add_users(&store, &[person, owner, agent]).await;
    let mut tx = store.begin().await.unwrap();
    let computer = ComputerId::new();
    tx.record_agent_owner(agent, owner).await.unwrap();
    tx.record_session_agent(agent, computer).await.unwrap();
    tx.set_audit_opt_out(opt_out(person, true)).await.unwrap();
    tx.set_audit_opt_out(opt_out(agent, true)).await.unwrap();
    tx.set_audit_opt_out(opt_out(agent, false)).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let members = tx.audit_members(&[agent, person, owner]).await.unwrap();
    let expected = [
        AuditMember {
            user: agent,
            owner: Some(owner),
            computer: Some(computer),
            opted_out: false,
        },
        AuditMember {
            user: person,
            owner: None,
            computer: None,
            opted_out: true,
        },
        AuditMember {
            user: owner,
            owner: None,
            computer: None,
            opted_out: false,
        },
    ];
    assert_eq!(members, expected);
    tx.rollback().await.unwrap();
}

async fn an_opt_out_needs_a_known_user<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let mut tx = store.begin().await.unwrap();
    assert!(
        tx.set_audit_opt_out(opt_out(UserId::new(), true))
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}

fn state(recorded: bool, snapshot_due: bool) -> RecordingState {
    RecordingState {
        recorded,
        snapshot_due,
    }
}

async fn the_recording_state_is_kept_per_conversation<B: Backend>(backend: &B) {
    let chat = conversation();
    let store = store_with(backend, chat.clone()).await;
    let mut tx = store.begin().await.unwrap();
    assert_eq!(tx.audit_recording(chat.id).await.unwrap(), None);
    tx.set_audit_recording(chat.id, state(true, true), start())
        .await
        .unwrap();
    tx.set_audit_recording(chat.id, state(false, true), start())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let kept = tx.audit_recording(chat.id).await.unwrap();
    assert_eq!(kept, Some(state(false, true)));
    let other = tx.audit_recording(ConversationId::new()).await.unwrap();
    assert_eq!(other, None);
    tx.rollback().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let unknown = tx.set_audit_recording(ConversationId::new(), state(true, true), start());
    assert!(unknown.await.is_err());
    tx.rollback().await.unwrap();
}

async fn recorded_messages_keep_their_latest_captured_revision<B: Backend>(backend: &B) {
    let chat = conversation();
    let store = store_with(backend, chat.clone()).await;
    let (recorded, other) = (MessageId::new(), MessageId::new());
    let mut tx = store.begin().await.unwrap();
    tx.mark_audit_message(chat.id, recorded, Some(1))
        .await
        .unwrap();
    tx.mark_audit_message(chat.id, recorded, Some(3))
        .await
        .unwrap();
    tx.mark_audit_message(chat.id, other, None).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let captured = |seq| Some(RecordedMessage { captured_seq: seq });
    assert_eq!(tx.audit_message(recorded).await.unwrap(), captured(Some(3)));
    assert_eq!(tx.audit_message(other).await.unwrap(), captured(None));
    assert_eq!(tx.audit_message(MessageId::new()).await.unwrap(), None);
    tx.rollback().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let unknown = tx.mark_audit_message(ConversationId::new(), MessageId::new(), None);
    assert!(unknown.await.is_err());
    tx.rollback().await.unwrap();
}
async fn the_last_run_and_the_recorded_conversations_are_kept<B: Backend>(backend: &B) {
    let (first, second) = (conversation(), conversation());
    let store = store_with(backend, first.clone()).await;
    let mut tx = store.begin().await.unwrap();
    tx.insert_conversation(second.clone()).await.unwrap();
    assert_eq!(tx.audit_run().await.unwrap(), None);
    tx.begin_audit_on(start()).await.unwrap();
    assert!(
        !tx.claim_audit_off(0, start()).await.unwrap(),
        "another generation"
    );
    assert!(tx.claim_audit_off(1, start()).await.unwrap());
    for chat in [&first, &second] {
        tx.set_audit_recording(chat.id, state(true, false), start())
            .await
            .unwrap();
    }
    assert!(
        !tx.finish_audit_off(1, start()).await.unwrap(),
        "still recorded"
    );
    tx.commit().await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let claimed = AuditRun {
        enabled: false,
        generation: 1,
        swept: false,
    };
    assert_eq!(tx.audit_run().await.unwrap(), Some(claimed));
    assert_eq!(tx.lock_audit_run().await.unwrap(), Some(claimed));
    let mut both = vec![first.id, second.id];
    both.sort();
    assert_eq!(tx.recorded_conversations(10).await.unwrap(), both);
    assert_eq!(tx.recorded_conversations(1).await.unwrap(), both[..1]);
    tx.set_audit_recording(both[0], state(false, false), start())
        .await
        .unwrap();
    assert_eq!(tx.recorded_conversations(10).await.unwrap(), both[1..]);
    tx.set_audit_recording(both[1], state(false, false), start())
        .await
        .unwrap();
    assert!(
        !tx.finish_audit_off(2, start()).await.unwrap(),
        "another generation"
    );
    assert!(tx.finish_audit_off(1, start()).await.unwrap());
    let swept = AuditRun {
        swept: true,
        ..claimed
    };
    assert_eq!(tx.audit_run().await.unwrap(), Some(swept));
    tx.rollback().await.unwrap();
}

fn versions(bridge: &str) -> AgentVersions {
    AgentVersions {
        bridge: bridge.to_string(),
        tray: "2.0.0".to_string(),
        backend_name: "coda".to_string(),
        backend_version: "3.1".to_string(),
    }
}

async fn an_agent_batch_is_claimed_once_and_old_claims_are_pruned<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (owner, agent, other) = (UserId::new(), UserId::new(), UserId::new());
    add_users(&store, &[owner, agent, other]).await;
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = store.begin().await.unwrap();

    assert!(tx.claim_agent_batch(first, agent, start()).await.unwrap());
    assert!(!tx.claim_agent_batch(first, agent, start()).await.unwrap());
    assert!(
        tx.claim_agent_batch(first, other, start()).await.unwrap(),
        "another agent's batch id is its own"
    );
    let later = start() + TimeDelta::days(2);
    assert!(tx.claim_agent_batch(second, agent, later).await.unwrap());
    assert!(
        tx.claim_agent_batch(first, agent, later).await.unwrap(),
        "a claim older than a day is forgotten"
    );
    tx.rollback().await.unwrap();
}

async fn an_agent_client_may_report_again_and_only_an_agent_reports<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (owner, agent) = (UserId::new(), UserId::new());
    add_users(&store, &[owner, agent]).await;
    let mut tx = store.begin().await.unwrap();
    tx.record_agent_owner(agent, owner).await.unwrap();

    tx.report_agent_client(agent, &versions("1.0.0"), start())
        .await
        .unwrap();
    tx.report_agent_client(agent, &versions("1.1.0"), start())
        .await
        .unwrap();
    let unknown = versions("1");
    let refused = tx
        .report_agent_client(UserId::new(), &unknown, start())
        .await;

    assert!(refused.is_err(), "only an agent reports");
    tx.rollback().await.unwrap();
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        queued_records_are_read_back_in_order,
        a_rolled_back_change_drops_its_record,
        a_full_outbox_refuses_counted_records_and_the_sink_starts_unhealthy,
        the_current_settings_change_once_for_each_new_version,
        members_report_their_owner_and_latest_opt_out,
        an_opt_out_needs_a_known_user,
        the_recording_state_is_kept_per_conversation,
        recorded_messages_keep_their_latest_captured_revision,
        the_last_run_and_the_recorded_conversations_are_kept,
        an_agent_batch_is_claimed_once_and_old_claims_are_pruned,
        an_agent_client_may_report_again_and_only_an_agent_reports,
    ]
}
