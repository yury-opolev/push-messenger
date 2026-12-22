//! `RecordAgentActions` and the correlation ids of a send, over the in-memory store.

use std::sync::Arc;

use chrono::Utc;
use push_audit::record::agent::{ActionOutcome, McpStatus};
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit::{AuditConfig, Content, EventFamily};
use push_domain::audit::{AuditSettings, AuditTx};
use push_domain::{
    ConversationId, DeviceId, InMemoryStore, ManualClock, Messaging, RecordingNotifier, Store, Tx,
    UserId,
};
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::{IdentifyRequest, SendRequest, SyncRequest};
use push_proto::v1::{
    AgentAction, AgentLoopPaused, AgentMcpCall, AgentMcpStatus, AgentOutcome, AgentPermission,
    AgentPermissionDecision, AgentToolCall, AgentTurn, AgentTurnPhase, Capability, ContentType,
    Deliver, ErrorCode, RecordAgentActions, Send, agent_action,
};
use push_proto::{error_from_status, id_bytes};
use tonic::{Code, Request, Status};
use uuid::Uuid;

use super::{MAX_ACTIONS, record};
use crate::grpc::MessagingApi;

type Svc = Messaging<InMemoryStore, Arc<ManualClock>, Arc<RecordingNotifier>>;

struct World {
    svc: Arc<Svc>,
    store: InMemoryStore,
    owner: UserId,
    agent: UserId,
    chat: ConversationId,
}

fn config() -> AuditConfig {
    AuditConfig {
        enabled: true,
        content: Content::Full,
        include: vec![EventFamily::AgentActions, EventFamily::Messages],
        ..AuditConfig::default()
    }
}

async fn world(config: Option<AuditConfig>) -> World {
    let clock = Arc::new(ManualClock::new(Utc::now()));
    let notifier = Arc::new(RecordingNotifier::default());
    let store = InMemoryStore::default();
    let mut svc = Messaging::new(store.clone(), clock, notifier);
    if let Some(config) = config {
        svc = svc.with_audit(AuditSettings::new(config));
    }
    let (owner, agent) = (UserId::new(), UserId::new());
    svc.register_user(owner).await.unwrap();
    svc.register_user(agent).await.unwrap();
    svc.enroll_agent(owner, agent).await.unwrap();
    let chat = svc.open_direct(owner, agent).await.unwrap();
    World {
        svc: Arc::new(svc),
        store,
        owner,
        agent,
        chat,
    }
}

fn turn() -> AgentAction {
    AgentAction {
        event: Some(agent_action::Event::Turn(AgentTurn {
            phase: AgentTurnPhase::Started.into(),
            ..AgentTurn::default()
        })),
        ..AgentAction::default()
    }
}

fn tool(arguments: &str) -> AgentAction {
    AgentAction {
        event: Some(agent_action::Event::ToolCall(AgentToolCall {
            action: "send_message".into(),
            outcome: AgentOutcome::Refused.into(),
            reason: "not_allowed_by_owner".into(),
            arguments_json: arguments.into(),
            ..AgentToolCall::default()
        })),
        ..AgentAction::default()
    }
}

fn mcp(destination: &str) -> AgentAction {
    AgentAction {
        event: Some(agent_action::Event::McpCall(AgentMcpCall {
            connection: "files".into(),
            destination: destination.into(),
            method: "tools/call".into(),
            status: AgentMcpStatus::Ok.into(),
            duration_ms: 5,
            ..AgentMcpCall::default()
        })),
        ..AgentAction::default()
    }
}

fn batch(actions: Vec<AgentAction>) -> RecordAgentActions {
    RecordAgentActions {
        batch_id: id_bytes(Uuid::now_v7()),
        actions,
        ..RecordAgentActions::default()
    }
}

/// Every record queued so far.
async fn queued(world: &World) -> Vec<AuditRecord> {
    let mut tx = world.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 100).await.unwrap();
    tx.rollback().await.unwrap();
    rows.into_iter().map(|row| row.record).collect()
}

/// The records of agent actions.
async fn records(world: &World) -> Vec<AuditRecord> {
    let agent =
        |record: &AuditRecord| record.body.kind().family() == Some(EventFamily::AgentActions);
    queued(world).await.into_iter().filter(agent).collect()
}

fn payload(record: &AuditRecord) -> &Payload {
    match &record.body {
        Body::Plain(payload) => payload,
        Body::Sealed(_) => panic!("a sealed record"),
    }
}

fn code_of(status: &Status) -> ErrorCode {
    error_from_status(status).code()
}

#[tokio::test]
async fn a_valid_batch_is_answered_done_and_recorded() {
    let world = world(Some(config())).await;
    let mut action = tool(r#"{"text":"hi"}"#);
    action.conversation_id = id_bytes(world.chat.0);
    let call = batch(vec![
        turn(),
        action,
        mcp("https://mcp.example.com:8443/rpc"),
    ]);

    let answered = record(&world.svc, world.agent, call).await;

    assert!(answered.is_ok());
    let kinds: Vec<_> = records(&world)
        .await
        .iter()
        .map(|r| r.body.kind())
        .collect();
    assert_eq!(
        kinds,
        [
            RecordKind::TurnChanged,
            RecordKind::ActionTaken,
            RecordKind::McpCall
        ]
    );
}

#[tokio::test]
async fn a_person_is_not_allowed_and_audit_off_is_not_available() {
    let on = world(Some(config())).await;
    let off = world(None).await;

    let person = record(&on.svc, on.owner, batch(vec![turn()])).await;
    let unavailable = record(&off.svc, off.agent, batch(vec![turn()])).await;

    assert_eq!(code_of(&person.unwrap_err()), ErrorCode::NotAllowed);
    assert_eq!(code_of(&unavailable.unwrap_err()), ErrorCode::NotAvailable);
}

#[tokio::test]
async fn a_batch_with_a_bad_id_or_too_many_actions_is_invalid() {
    let world = world(Some(config())).await;
    let mut short_batch_id = batch(vec![turn()]);
    short_batch_id.batch_id = vec![1, 2, 3];
    let mut short_event_id = turn();
    short_event_id.event_id = vec![1];
    let mut turn_without_correlation = turn();
    turn_without_correlation.turn_id = id_bytes(Uuid::now_v7());
    let mut bad_conversation = turn();
    bad_conversation.conversation_id = vec![9; 17];
    let calls = [
        short_batch_id,
        batch(vec![short_event_id]),
        batch(vec![turn_without_correlation]),
        batch(vec![bad_conversation]),
        batch(vec![turn(); MAX_ACTIONS + 1]),
    ];

    for call in calls {
        let refused = record(&world.svc, world.agent, call).await.unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument);
        assert_eq!(code_of(&refused), ErrorCode::Invalid);
    }
    assert!(records(&world).await.is_empty());
    let full = batch(vec![turn(); MAX_ACTIONS]);
    assert!(record(&world.svc, world.agent, full).await.is_ok());
}

#[tokio::test]
async fn a_label_that_is_free_text_is_invalid() {
    let world = world(Some(config())).await;
    let mut action = turn();
    action.event = Some(agent_action::Event::LoopPaused(AgentLoopPaused {
        reason: "the owner said password=hunter2".into(),
    }));

    let refused = record(&world.svc, world.agent, batch(vec![action])).await;

    assert_eq!(code_of(&refused.unwrap_err()), ErrorCode::Invalid);
}

#[tokio::test]
async fn arguments_that_are_too_big_or_hold_a_secret_are_dropped_and_the_action_stays() {
    let world = world(Some(config())).await;
    let too_big = format!(r#"{{"text":"{}"}}"#, "a".repeat(5 * 1024));
    let secrets = [
        r#"{"header":"Bearer abcdefghijklmnopqrstuvwxyz012345"}"#,
        r#"{"note":"password=hunter2"}"#,
        r#"{"key":"ghp_abcdefghijklmnopqrstuvwxyz0123456789"}"#,
        r#"{"url":"https://h.example/p?code=x"}"#,
        r#"{"key":"AKIAABCDEFGHIJKLMNOP"}"#,
        "not json",
    ];
    let mut actions: Vec<_> = secrets.iter().map(|text| tool(text)).collect();
    actions.push(tool(&too_big));
    actions.push(tool(r#"{"text":"fine"}"#));

    record(&world.svc, world.agent, batch(actions))
        .await
        .unwrap();

    let seen: Vec<(bool, bool, Option<String>)> = records(&world)
        .await
        .iter()
        .map(|record| match payload(record) {
            Payload::ActionTaken(action) => {
                assert_eq!(action.outcome, ActionOutcome::Refused);
                let reason = action
                    .reason
                    .as_ref()
                    .map(|reason| reason.as_str().to_owned());
                (action.arguments.is_some(), action.arguments_refused, reason)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    let policy = Some("not_allowed_by_owner".to_owned());
    let mut expected = vec![(false, true, policy.clone()); secrets.len() + 1];
    expected.push((true, false, policy));
    assert_eq!(
        seen, expected,
        "the policy's reason stays, the refusal is its own flag"
    );
}

#[tokio::test]
async fn an_action_without_a_reason_has_no_reason_when_its_arguments_are_refused() {
    let world = world(Some(config())).await;
    let mut action = tool(r#"{"note":"password=hunter2"}"#);
    if let Some(agent_action::Event::ToolCall(call)) = action.event.as_mut() {
        call.reason.clear();
    }

    record(&world.svc, world.agent, batch(vec![action]))
        .await
        .unwrap();

    match payload(&records(&world).await[0]) {
        Payload::ActionTaken(action) => {
            assert_eq!(
                (action.reason.clone(), action.arguments_refused),
                (None, true)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_mcp_call_with_refused_arguments_says_so() {
    let world = world(Some(config())).await;
    let mut refused = mcp("mcp.example.com");
    let mut fine = mcp("mcp.example.com");
    for (action, json) in [
        (&mut refused, r#"{"k":"password=hunter2"}"#),
        (&mut fine, r#"{"k":1}"#),
    ] {
        if let Some(agent_action::Event::McpCall(call)) = action.event.as_mut() {
            call.arguments_json = json.into();
        }
    }

    record(&world.svc, world.agent, batch(vec![refused, fine]))
        .await
        .unwrap();

    let seen: Vec<(bool, bool)> = records(&world)
        .await
        .iter()
        .map(|record| match payload(record) {
            Payload::McpCall(call) => (call.arguments.is_some(), call.arguments_refused),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(seen, [(false, true), (true, false)]);
}
#[tokio::test]
async fn the_dropped_events_of_a_bridge_and_of_the_server_are_counted_in_the_metrics() {
    let world = world(Some(config())).await;
    let before = dropped_counts();
    let mut call = batch(vec![
        mcp("https://u:p@mcp.example.com"),
        mcp("mcp.example.com:8443"),
    ]);
    call.dropped = 7;

    record(&world.svc, world.agent, call).await.unwrap();

    let (bridge, server) = dropped_counts();
    assert!(bridge >= before.0 + 7, "{bridge} after {}", before.0);
    assert!(server > before.1, "{server} after {}", before.1);
    let text = super::render_metrics();
    assert!(text.contains("# TYPE push_agent_actions_dropped_total counter"));
    assert!(text.contains("push_agent_actions_dropped_total{by=\"bridge\"}"));
    assert!(text.contains("push_agent_actions_dropped_total{by=\"server\"}"));
}

/// The two totals of the metrics, as the bridge and the server dropped them.
fn dropped_counts() -> (u64, u64) {
    let text = super::render_metrics();
    let total = |by: &str| {
        let line = text
            .lines()
            .find(|line| {
                line.starts_with(&format!("push_agent_actions_dropped_total{{by=\"{by}\"}}"))
            })
            .unwrap();
        line.rsplit(' ').next().unwrap().parse().unwrap()
    };
    (total("bridge"), total("server"))
}

#[tokio::test]
async fn an_mcp_call_to_a_destination_with_secrets_is_dropped_whole() {
    let world = world(Some(config())).await;
    let calls = vec![
        mcp("https://u:p@mcp.example.com"),
        mcp("https://mcp.example.com/rpc?token=x"),
        mcp("mcp.example.com:8443"),
    ];

    record(&world.svc, world.agent, batch(calls)).await.unwrap();

    let records = records(&world).await;
    assert_eq!(records.len(), 1);
    match payload(&records[0]) {
        Payload::McpCall(call) => {
            assert_eq!(call.destination.as_str(), "mcp.example.com:8443");
            assert_eq!(call.status, McpStatus::Ok);
        }
        other => panic!("{other:?}"),
    }
}

/// A send of `body` by the agent, with the ids when `ids` is set.
fn send(world: &World, device: DeviceId, body: &str, ids: Option<[Uuid; 3]>) -> SendRequest {
    let [correlation_id, turn_id, trigger_message_id] = ids.map_or([None; 3], |ids| ids.map(Some));
    let bytes = |id: Option<Uuid>| id.map(id_bytes).unwrap_or_default();
    SendRequest {
        user_id: id_bytes(world.agent.0),
        device_id: id_bytes(device.0),
        send: Some(Send {
            client_msg_id: id_bytes(Uuid::now_v7()),
            conversation_id: id_bytes(world.chat.0),
            content_type: ContentType::Text.into(),
            body: body.as_bytes().to_vec(),
            correlation_id: bytes(correlation_id),
            turn_id: bytes(turn_id),
            trigger_message_id: bytes(trigger_message_id),
            ..Send::default()
        }),
    }
}

/// A way to break the ids of a send.
type Wrong = fn(&mut Send);

/// Registers a device of `user`.
async fn device_of(world: &World, user: UserId) -> DeviceId {
    let device = DeviceId::new();
    world.svc.device_registered(device, user).await.unwrap();
    device
}

#[tokio::test]
async fn a_correlated_send_is_recorded_and_its_recipient_sees_no_difference() {
    let world = world(Some(config())).await;
    let api = MessagingApi::new(Arc::clone(&world.svc));
    let device = device_of(&world, world.agent).await;
    let owner_device = device_of(&world, world.owner).await;
    let ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    api.send(Request::new(send(&world, device, "same", Some(ids))))
        .await
        .unwrap();
    api.send(Request::new(send(&world, device, "same", None)))
        .await
        .unwrap();

    let sync = SyncRequest {
        device_id: id_bytes(owner_device.0),
        limit: 10,
    };
    let delivered = api
        .sync(Request::new(sync))
        .await
        .unwrap()
        .into_inner()
        .entries;

    let neutral = |mut entry: Deliver| {
        (entry.seq, entry.server_ts) = (0, 0);
        (entry.message_id, entry.client_msg_id) = (Vec::new(), Vec::new());
        entry
    };
    let both: Vec<_> = delivered.into_iter().map(neutral).collect();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0], both[1]);
    let sent: Vec<_> = queued(&world)
        .await
        .into_iter()
        .filter(|record| record.body.kind() == RecordKind::MessageSent)
        .collect();
    let first = sent[0].correlation.as_ref().unwrap();
    assert_eq!(first.correlation_id, ids[0]);
    assert_eq!(first.turn_id, Some(ids[1]));
    assert_eq!(first.trigger_message_id, Some(ids[2]));
    assert_eq!(sent[1].correlation, None);
}

#[tokio::test]
async fn a_send_with_ids_of_the_wrong_length_or_without_a_correlation_is_invalid() {
    let world = world(Some(config())).await;
    let api = MessagingApi::new(Arc::clone(&world.svc));
    let device = device_of(&world, world.agent).await;
    let cases: [(&str, Wrong); 3] = [
        ("short", |send| send.correlation_id = vec![1, 2]),
        ("alone", |send| send.turn_id = id_bytes(Uuid::now_v7())),
        ("trigger", |send| {
            send.correlation_id = id_bytes(Uuid::now_v7());
            send.trigger_message_id = vec![7; 3];
        }),
    ];

    for (name, wrong) in cases {
        let mut request = send(&world, device, name, None);
        wrong(request.send.as_mut().unwrap());
        let refused = api.send(Request::new(request)).await.unwrap_err();
        assert_eq!(code_of(&refused), ErrorCode::Invalid, "{name}");
    }
}
#[tokio::test]
async fn identify_offers_agent_actions_and_their_arguments_to_agents_only() {
    let world = world(Some(config())).await;
    let api = MessagingApi::new(Arc::clone(&world.svc));
    let mut offered = Vec::new();
    for user in [world.agent, world.owner] {
        let device = device_of(&world, user).await;
        let identify = IdentifyRequest {
            user_id: id_bytes(user.0),
            device_id: id_bytes(device.0),
            issued_at: Utc::now().timestamp(),
        };
        let answer = api
            .identify(Request::new(identify))
            .await
            .unwrap()
            .into_inner();
        let capabilities = answer
            .capabilities
            .contains(&Capability::AgentActions.into());
        offered.push((capabilities, answer.audit.unwrap().agent_arguments));
    }

    assert_eq!(offered, [(true, true), (false, false)]);
}

#[tokio::test]
async fn a_batch_over_the_byte_limit_is_invalid_and_a_smaller_one_is_taken() {
    let world = world(Some(config())).await;
    let arguments = format!(r#"{{"text":"{}"}}"#, "a".repeat(4000));
    let too_big = batch(vec![tool(&arguments); MAX_ACTIONS]);
    let fits = batch(vec![tool(&arguments); 24]);

    let refused = record(&world.svc, world.agent, too_big).await.unwrap_err();

    assert_eq!(code_of(&refused), ErrorCode::Invalid);
    assert!(refused.message().contains("split"), "{}", refused.message());
    assert!(records(&world).await.is_empty());
    assert!(record(&world.svc, world.agent, fits).await.is_ok());
}

#[tokio::test]
async fn a_permission_decision_is_attributed_to_the_owner_whatever_the_bridge_says() {
    let world = world(Some(config())).await;
    let stranger = UserId::new();
    let decided = |approver: UserId| AgentAction {
        event: Some(agent_action::Event::Permission(AgentPermission {
            request: "run_command".into(),
            decision: AgentPermissionDecision::Allowed.into(),
            approver: id_bytes(approver.0),
            ..AgentPermission::default()
        })),
        ..AgentAction::default()
    };

    let call = batch(vec![decided(stranger), decided(world.owner)]);
    record(&world.svc, world.agent, call).await.unwrap();

    let approvers: Vec<_> = records(&world)
        .await
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::PermissionDecided(decided) => Some(decided.approver),
            _ => None,
        })
        .collect();
    assert_eq!(approvers, [Some(world.owner.0)]);
}
