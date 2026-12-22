//! Agent action records, through the service with the memory store.

use chrono::{TimeDelta, Utc};
use push_audit::record::agent::{
    ActionOutcome, ActionTaken, ActionsDropped, CorrelationQuality, LoopPaused, McpCall, McpStatus,
    PermissionDecided, PermissionDecision, TurnChanged, TurnPhase,
};
use push_audit::record::{ActorKind, AuditRecord, Body, Payload, RecordKind};
use push_audit::{Arguments, AuditConfig, Content, Destination, EventFamily, Label, OptOutRule};
use serde_json::json;
use uuid::Uuid;

use super::{AgentActionBatch, AgentEvent, AgentVersions, AuditSettings, AuditTx, OptOutChange};
use crate::correlation::SendCorrelation;
use crate::error::DomainError;
use crate::ids::{ConversationId, UserId};
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};

fn config() -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        content: Content::Full,
        include: vec![EventFamily::AgentActions],
        ..AuditConfig::default()
    };
    config.opt_out.agents = OptOutRule::Allowed;
    config.opt_out.people = OptOutRule::Allowed;
    config
}

/// A service, an owner with an agent, and their direct chat.
async fn world(config: AuditConfig) -> (TestService, UserId, UserId, ConversationId) {
    let svc = service().0.with_audit(AuditSettings::new(config));
    let owner = user(&svc).await;
    let agent = user(&svc).await;
    svc.enroll_agent(owner, agent).await.unwrap();
    let chat = svc.open_direct(owner, agent).await.unwrap();
    (svc, owner, agent, chat)
}

fn label(text: &str) -> Label {
    Label::parse(text).unwrap()
}

fn turn() -> Payload {
    Payload::TurnChanged(TurnChanged {
        phase: TurnPhase::Started,
        provenance: None,
        error: None,
    })
}

fn action(arguments: bool) -> Payload {
    Payload::ActionTaken(ActionTaken {
        action_id: Uuid::now_v7(),
        action: label("send_message"),
        target: None,
        arguments: arguments.then(|| Arguments::redacted(json!({ "text": "hi" }))),
        arguments_refused: false,
        outcome: ActionOutcome::Allowed,
        reason: None,
        result_status: None,
        result_size: None,
        duration_ms: Some(3),
    })
}

fn mcp(arguments: bool) -> Payload {
    Payload::McpCall(McpCall {
        connection: label("files"),
        destination: Destination::parse("mcp.example.com:443").unwrap(),
        method: label("tools/call"),
        tool: Some(label("read_file")),
        arguments: arguments.then(|| Arguments::redacted(json!({ "path": "a" }))),
        arguments_refused: false,
        status: McpStatus::Ok,
        error_code: None,
        result_size: None,
        duration_ms: 4,
        correlation: CorrelationQuality::Exact,
        candidate_turns: Vec::new(),
    })
}

fn event(conversation: Option<ConversationId>, payload: Payload) -> AgentEvent {
    AgentEvent {
        client_ts: Some(Utc::now() - TimeDelta::seconds(5)),
        correlation: None,
        conversation,
        payload,
    }
}

fn batch(events: Vec<AgentEvent>) -> AgentActionBatch {
    AgentActionBatch {
        batch_id: Uuid::now_v7(),
        events,
        versions: None,
        dropped: 0,
    }
}

async fn records(svc: &TestService) -> Vec<AuditRecord> {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    let records = rows.into_iter().map(|row| row.record);
    records
        .filter(|record| record.body.kind().family() == Some(EventFamily::AgentActions))
        .collect()
}

fn payload(record: &AuditRecord) -> &Payload {
    match &record.body {
        Body::Plain(payload) => payload,
        Body::Sealed(_) => panic!("a sealed record"),
    }
}

fn arguments_of(record: &AuditRecord) -> Vec<bool> {
    match payload(record) {
        Payload::ActionTaken(action) => vec![action.arguments.is_some()],
        Payload::McpCall(call) => vec![call.arguments.is_some()],
        _ => Vec::new(),
    }
}

#[tokio::test]
async fn a_person_cannot_record_agent_actions() {
    let (svc, owner, _, chat) = world(config()).await;

    let refused = svc
        .record_agent_actions(owner, batch(vec![event(Some(chat), turn())]))
        .await;

    assert_eq!(refused, Err(DomainError::NotAllowed));
    assert!(records(&svc).await.is_empty());
}

#[tokio::test]
async fn agent_actions_are_not_available_while_audit_is_off_or_leaves_them_out() {
    let off = AuditConfig {
        enabled: false,
        ..config()
    };
    let no_agent_actions = AuditConfig {
        include: vec![EventFamily::Messages],
        ..config()
    };
    for config in [off, no_agent_actions] {
        let (svc, _, agent, chat) = world(config).await;

        let refused = svc
            .record_agent_actions(agent, batch(vec![event(Some(chat), turn())]))
            .await;

        assert!(matches!(refused, Err(DomainError::NotAvailable(_))));
        assert!(records(&svc).await.is_empty());
    }
}

#[tokio::test]
async fn every_kind_of_event_becomes_its_record_with_its_actor_and_ids() {
    let (svc, owner, agent, chat) = world(config()).await;
    let ids = SendCorrelation {
        correlation_id: Uuid::now_v7(),
        turn_id: Some(Uuid::now_v7()),
        trigger_message_id: Some(Uuid::now_v7()),
    };
    let payloads = [
        turn(),
        action(true),
        mcp(true),
        Payload::PermissionDecided(PermissionDecided {
            request: label("run_command"),
            decision: PermissionDecision::Allowed,
            approver: Some(owner.0),
            opened_at: None,
        }),
        Payload::LoopPaused(LoopPaused {
            reason: label("agent_turns"),
        }),
    ];
    let events = payloads
        .into_iter()
        .map(|payload| AgentEvent {
            correlation: Some(ids.clone()),
            ..event(Some(chat), payload)
        })
        .collect();

    svc.record_agent_actions(agent, batch(events))
        .await
        .unwrap();

    let records = records(&svc).await;
    let kinds: Vec<_> = records.iter().map(|record| record.body.kind()).collect();
    let expected = [
        RecordKind::TurnChanged,
        RecordKind::ActionTaken,
        RecordKind::McpCall,
        RecordKind::PermissionDecided,
        RecordKind::LoopPaused,
    ];
    assert_eq!(kinds, expected);
    for record in &records {
        assert_eq!(record.actor.kind, ActorKind::Agent);
        assert_eq!(record.actor.id, agent.0);
        assert_eq!(record.actor.owner_id, Some(owner.0));
        assert_eq!(record.conversation_id, Some(chat.0));
        assert_eq!(record.correlation, Some(ids.clone().into()));
        assert!(record.client_ts.is_some());
    }
}

#[tokio::test]
async fn an_event_of_a_conversation_the_agent_is_not_in_or_that_is_not_recorded_is_skipped() {
    let (svc, owner, agent, chat) = world(config()).await;
    let stranger = user(&svc).await;
    befriend(&svc, owner, stranger).await;
    let foreign = svc.open_direct(owner, stranger).await.unwrap();
    let mut tx = svc.store.begin().await.unwrap();
    for user in [owner, agent] {
        let change = OptOutChange {
            user,
            opted_out: true,
            changed_by: owner,
            at: svc.now(),
        };
        tx.set_audit_opt_out(change).await.unwrap();
    }
    tx.commit().await.unwrap();
    let events = vec![
        event(Some(chat), turn()),
        event(Some(foreign), turn()),
        event(Some(ConversationId::new()), turn()),
    ];

    svc.record_agent_actions(agent, batch(events))
        .await
        .unwrap();

    assert!(records(&svc).await.is_empty());
}

#[tokio::test]
async fn an_event_without_a_conversation_is_recorded_unless_the_agent_opted_out() {
    let (svc, _, agent, _) = world(config()).await;
    svc.record_agent_actions(agent, batch(vec![event(None, mcp(false))]))
        .await
        .unwrap();
    let recorded = records(&svc).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].conversation_id, None);
    assert_eq!(recorded[0].actor.id, agent.0);

    let mut tx = svc.store.begin().await.unwrap();
    let change = OptOutChange {
        user: agent,
        opted_out: true,
        changed_by: agent,
        at: svc.now(),
    };
    tx.set_audit_opt_out(change).await.unwrap();
    tx.commit().await.unwrap();
    svc.record_agent_actions(agent, batch(vec![event(None, mcp(false))]))
        .await
        .unwrap();

    assert_eq!(records(&svc).await.len(), 1, "the opt-out counts");
}

#[tokio::test]
async fn metadata_keeps_arguments_out_and_full_keeps_them() {
    for (content, kept) in [(Content::Metadata, false), (Content::Full, true)] {
        let (svc, _, agent, chat) = world(AuditConfig {
            content,
            ..config()
        })
        .await;
        let events = vec![event(Some(chat), action(true)), event(None, mcp(true))];

        svc.record_agent_actions(agent, batch(events))
            .await
            .unwrap();

        let kept_arguments: Vec<_> = records(&svc).await.iter().flat_map(arguments_of).collect();
        assert_eq!(kept_arguments, [kept, kept]);
    }
}

#[tokio::test]
async fn a_batch_sent_again_is_recorded_once() {
    let (svc, _, agent, chat) = world(config()).await;
    let batch = batch(vec![event(Some(chat), turn())]);

    svc.record_agent_actions(agent, batch.clone())
        .await
        .unwrap();
    svc.record_agent_actions(agent, batch).await.unwrap();

    assert_eq!(records(&svc).await.len(), 1);
}

#[tokio::test]
async fn a_full_outbox_refuses_and_counts_the_events_but_the_batch_is_accepted() {
    let mut bounded = config();
    bounded.buffer.max_records = 1;
    let (svc, _, agent, chat) = world(bounded).await;
    let events = vec![event(Some(chat), turn()); 3];

    svc.record_agent_actions(agent, batch(events))
        .await
        .unwrap();

    assert_eq!(records(&svc).await.len(), 1);
    let tx = svc.store.begin().await.unwrap();
    assert_eq!(tx.audit_refused(), 2);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn reported_versions_need_an_agent() {
    let (svc, _, agent, _) = world(config()).await;
    let versions = AgentVersions {
        bridge: "1".into(),
        tray: "2".into(),
        backend_name: "coda".into(),
        backend_version: "3".into(),
    };
    let reporting = AgentActionBatch {
        versions: Some(versions),
        ..batch(Vec::new())
    };

    assert_eq!(svc.record_agent_actions(agent, reporting).await, Ok(()));
}

fn gaps(records: &[AuditRecord]) -> Vec<ActionsDropped> {
    records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::ActionsDropped(gap) => Some(gap.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn events_the_bridge_dropped_leave_a_record_of_the_gap() {
    let (svc, owner, agent, _) = world(config()).await;
    let counted = AgentActionBatch {
        dropped: 3,
        ..batch(Vec::new())
    };

    svc.record_agent_actions(agent, counted.clone())
        .await
        .unwrap();
    svc.record_agent_actions(agent, counted).await.unwrap();
    svc.record_agent_actions(agent, batch(Vec::new()))
        .await
        .unwrap();

    let records = records(&svc).await;
    let expected = ActionsDropped {
        buffer_full: 3,
        not_member: 0,
    };
    assert_eq!(gaps(&records), [expected], "once, and none without a gap");
    assert_eq!(records[0].actor.id, agent.0);
    assert_eq!(records[0].actor.owner_id, Some(owner.0));
    assert_eq!(records[0].conversation_id, None);
}

#[tokio::test]
async fn a_permission_decision_names_the_owner_and_refuses_another_approver() {
    let (svc, owner, agent, chat) = world(config()).await;
    let stranger = user(&svc).await;
    let decided = |decision, approver: Option<UserId>| {
        event(
            Some(chat),
            Payload::PermissionDecided(PermissionDecided {
                request: label("run_command"),
                decision,
                approver: approver.map(|id| id.0),
                opened_at: None,
            }),
        )
    };
    let events = vec![
        decided(PermissionDecision::Allowed, Some(stranger)),
        decided(PermissionDecision::Denied, None),
        decided(PermissionDecision::Allowed, Some(owner)),
        decided(PermissionDecision::Expired, Some(stranger)),
    ];

    svc.record_agent_actions(agent, batch(events))
        .await
        .unwrap();

    let records = records(&svc).await;
    let approvers: Vec<_> = records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::PermissionDecided(decided) => Some(decided.approver),
            _ => None,
        })
        .collect();
    assert_eq!(approvers, [Some(owner.0), Some(owner.0), None]);
    let expected = ActionsDropped {
        buffer_full: 0,
        not_member: 1,
    };
    assert_eq!(gaps(&records), [expected]);
}

#[tokio::test]
async fn events_of_a_conversation_the_agent_is_not_in_are_counted_in_the_gap() {
    let (svc, owner, agent, chat) = world(config()).await;
    let stranger = user(&svc).await;
    befriend(&svc, owner, stranger).await;
    let foreign = svc.open_direct(owner, stranger).await.unwrap();
    let events = vec![
        event(Some(foreign), turn()),
        event(Some(ConversationId::new()), turn()),
        event(Some(chat), turn()),
    ];

    svc.record_agent_actions(agent, batch(events))
        .await
        .unwrap();

    let records = records(&svc).await;
    let expected = ActionsDropped {
        buffer_full: 0,
        not_member: 2,
    };
    assert_eq!(gaps(&records), [expected]);
    assert_eq!(records.len(), 2, "the turn of the real chat and the gap");
}
