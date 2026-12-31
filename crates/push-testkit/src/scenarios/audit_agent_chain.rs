//! A request that passes from an owner through one agent to another, as the trail holds it:
//! the owner's prompt, the first agent's turn and its message, the second agent's turn with
//! that message as its trigger, and what the second agent did in it. The agents' bridges
//! send their events as the server takes them (docs/audit-trail.md, "Agent actions").

use chrono::TimeDelta;
use push_audit::record::agent::{
    ActionOutcome, ActionTaken, CorrelationQuality, McpCall, McpStatus, PermissionDecided,
    PermissionDecision, Provenance, TurnChanged, TurnPhase,
};
use push_audit::record::{ActorKind, AuditRecord, Payload, Timestamp};
use push_audit::{Arguments, AuditConfig, Content, Destination, EventFamily, Label};
use push_domain::audit::{AgentActionBatch, AgentEvent, AuditSettings};
use push_domain::{
    AgentPolicy, ClientMsgId, ContentType, ConversationId, SendCorrelation, SendMessage,
};
use serde_json::json;
use uuid::Uuid;

use super::audit::{every_record, payload};
use crate::{Backend, Case, Person, World, case_list};

/// What the chain recorded, with the ids that tie it together.
pub struct AgentChain {
    /// Every queued record, in order.
    pub records: Vec<AuditRecord>,
    pub owner: Uuid,
    pub first_agent: Uuid,
    pub second_agent: Uuid,
    /// The owner's chat with the first agent.
    pub owner_chat: Uuid,
    /// The chat of the two agents.
    pub agents_chat: Uuid,
    /// The owner's message that prompted the first agent's turn.
    pub prompt: Uuid,
    /// The first agent's message to the second.
    pub relayed: Uuid,
}

/// Texts that must never reach the trail, each with a fragment to look for. The chain's MCP
/// call carries them in its arguments, as an agent's tool might.
pub const SECRETS: [(&str, &str); 12] = [
    (
        "Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345",
        "abcdefghijklmnop",
    ),
    ("Basic dXNlcjpwYXNzd29yZDEyMzQ1Njc4", "dXNlcjpwYXNz"),
    (
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJl",
        "eyJhbGci",
    ),
    ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "ghp_abcdefghij"),
    ("xoxb-1234567890-abcdefghijkl", "xoxb-1234567890"),
    ("AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGH"),
    (
        "-----BEGIN PRIVATE KEY-----MIIEvQIBADANBg-----END PRIVATE KEY-----",
        "MIIEvQIBADANBg",
    ),
    ("password=hunter2hunter2", "hunter2hunter2"),
    ("client_secret=sup3rs3cretvalue", "sup3rs3cretvalue"),
    ("https://h.example/p?code=x1y2z3secret", "x1y2z3secret"),
    ("https://user:pw0rdvalue@h.example/path", "pw0rdvalue"),
    (
        "http://[::1]:8080/cb?access_token=ipv6secret99",
        "ipv6secret99",
    ),
];

fn label(text: &str) -> Label {
    Label::parse(text).unwrap()
}

fn provenance() -> Provenance {
    Provenance {
        backend_name: label("coda"),
        backend_version: label("1.2.3"),
        model: None,
        bridge_version: Some(label("0.9.0")),
        tray_version: Some(label("0.9.1")),
    }
}

fn turn(phase: TurnPhase, started: bool) -> Payload {
    Payload::TurnChanged(TurnChanged {
        phase,
        provenance: started.then(provenance),
        error: None,
    })
}

fn action(name: &str, outcome: ActionOutcome, reason: Option<&str>) -> Payload {
    Payload::ActionTaken(ActionTaken {
        action_id: Uuid::now_v7(),
        action: label(name),
        target: None,
        arguments: Some(Arguments::redacted(json!({ "to": "@agent-b" }))),
        arguments_refused: false,
        outcome,
        reason: reason.map(label),
        result_status: Some(label(reason.unwrap_or("done"))),
        result_size: None,
        duration_ms: Some(12),
    })
}

/// An event of the turn `ids`, in `conversation`.
fn event(
    conversation: ConversationId,
    ids: &SendCorrelation,
    payload: Payload,
    at: chrono::DateTime<chrono::Utc>,
) -> AgentEvent {
    AgentEvent {
        client_ts: Some(at),
        correlation: Some(ids.clone()),
        conversation: Some(conversation),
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

async fn relay<B: Backend>(
    world: &World<B::Store>,
    from: &Person,
    chat: ConversationId,
    ids: &SendCorrelation,
) -> Uuid {
    let message = SendMessage {
        sender: from.user,
        device: from.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        content_type: ContentType::Text,
        body: b"please look into the weekly report".to_vec(),
        client_ts: None,
        attachments: Vec::new(),
        files_allowed: true,
        correlation: Some(ids.clone()),
        approvals_off: None,
    };
    world.svc.send_message(message).await.unwrap().message_id.0
}

fn config() -> AuditConfig {
    AuditConfig {
        enabled: true,
        content: Content::Full,
        include: vec![EventFamily::Messages, EventFamily::AgentActions],
        ..AuditConfig::default()
    }
}

/// The owner asks the first agent, which asks the second, which then works, with its
/// bridges reporting turns, actions, a permission answer and an MCP call.
pub async fn agent_chain<B: Backend>(backend: &B) -> AgentChain {
    let world = World::new(backend).await;
    let world = World {
        svc: world.svc.with_audit(AuditSettings::new(config())),
        ..world
    };
    let owner = world.person().await;
    let (first, second) = (
        world.free_agent(&owner).await,
        world.free_agent(&owner).await,
    );
    for agent in [&first, &second] {
        let policy = AgentPolicy::AutoAny;
        world
            .svc
            .set_agent_policy(owner.user, agent.user, policy)
            .await
            .unwrap();
    }
    let owner_chat = world.svc.open_direct(owner.user, first.user).await.unwrap();
    world
        .svc
        .contact_request(first.user, second.user)
        .await
        .unwrap();
    let agents_chat = world
        .svc
        .open_direct(first.user, second.user)
        .await
        .unwrap();
    let prompt = world.send(&owner, owner_chat, "ask the other agent").await;
    let now = world.svc.now();

    let first_ids = SendCorrelation {
        correlation_id: Uuid::now_v7(),
        turn_id: Some(Uuid::now_v7()),
        trigger_message_id: Some(prompt.message_id.0),
    };
    let reported = batch(vec![
        event(owner_chat, &first_ids, turn(TurnPhase::Started, true), now),
        event(
            owner_chat,
            &first_ids,
            action("send_message", ActionOutcome::Allowed, None),
            now,
        ),
    ]);
    world
        .svc
        .record_agent_actions(first.user, reported)
        .await
        .unwrap();
    let relayed = relay::<B>(&world, &first, agents_chat, &first_ids).await;
    let finished = batch(vec![event(
        owner_chat,
        &first_ids,
        turn(TurnPhase::Finished, false),
        now,
    )]);
    world
        .svc
        .record_agent_actions(first.user, finished)
        .await
        .unwrap();

    let second_ids = SendCorrelation {
        correlation_id: Uuid::now_v7(),
        turn_id: Some(Uuid::now_v7()),
        trigger_message_id: Some(relayed),
    };
    let opened = now + TimeDelta::seconds(1);
    let mcp = Payload::McpCall(McpCall {
        connection: label("notes"),
        destination: Destination::parse("api.example.com:8443").unwrap(),
        method: label("tools/call"),
        tool: Some(label("search")),
        arguments: Some(Arguments::redacted(json!({
            "query": "weekly report",
            "notes": SECRETS.map(|(text, _)| text),
        }))),
        arguments_refused: false,
        status: McpStatus::Ok,
        error_code: None,
        result_size: Some(120),
        duration_ms: 35,
        correlation: CorrelationQuality::Exact,
        candidate_turns: Vec::new(),
    });
    let permission = Payload::PermissionDecided(PermissionDecided {
        request: label("permission"),
        decision: PermissionDecision::Allowed,
        approver: Some(owner.user.0),
        opened_at: Some(Timestamp(opened)),
    });
    let working = batch(vec![
        event(
            agents_chat,
            &second_ids,
            turn(TurnPhase::Started, true),
            opened,
        ),
        event(
            agents_chat,
            &second_ids,
            action(
                "request_contact",
                ActionOutcome::Refused,
                Some("not_allowed_by_owner"),
            ),
            opened,
        ),
        event(agents_chat, &second_ids, permission, opened),
        event(agents_chat, &second_ids, mcp, opened),
        event(
            agents_chat,
            &second_ids,
            turn(TurnPhase::Finished, false),
            opened,
        ),
    ]);
    world
        .svc
        .record_agent_actions(second.user, working)
        .await
        .unwrap();

    AgentChain {
        records: every_record(&world).await,
        owner: owner.user.0,
        first_agent: first.user.0,
        second_agent: second.user.0,
        owner_chat: owner_chat.0,
        agents_chat: agents_chat.0,
        prompt: prompt.message_id.0,
        relayed,
    }
}

/// The records whose payload `pick` returns.
fn of<'a, T>(
    records: &'a [AuditRecord],
    pick: impl Fn(&'a Payload) -> Option<&'a T>,
) -> Vec<(&'a AuditRecord, &'a T)> {
    records
        .iter()
        .filter_map(|record| pick(payload(record)).map(|found| (record, found)))
        .collect()
}

fn turns(records: &[AuditRecord]) -> Vec<(&AuditRecord, &TurnChanged)> {
    of(records, |payload| match payload {
        Payload::TurnChanged(turn) => Some(turn),
        _ => None,
    })
}

async fn a_request_is_followable_from_the_owner_through_both_agents<B: Backend>(backend: &B) {
    let chain = agent_chain(backend).await;
    let records = &chain.records;

    let started: Vec<_> = turns(records)
        .into_iter()
        .filter(|(_, turn)| turn.phase == TurnPhase::Started)
        .collect();
    assert_eq!(started.len(), 2);
    let (first_turn, second_turn) = (started[0].0, started[1].0);
    let first_ids = first_turn.correlation.as_ref().unwrap();
    assert_eq!(
        first_ids.trigger_message_id,
        Some(chain.prompt),
        "the owner's message"
    );
    assert_eq!(first_turn.conversation_id, Some(chain.owner_chat));
    assert_eq!(
        (
            first_turn.actor.kind,
            first_turn.actor.id,
            first_turn.actor.owner_id
        ),
        (ActorKind::Agent, chain.first_agent, Some(chain.owner))
    );
    let relayed = of(records, |payload| match payload {
        Payload::MessageSent(sent) => Some(sent),
        _ => None,
    })
    .into_iter()
    .find(|(_, sent)| sent.message_id == chain.relayed)
    .expect("the relayed message is recorded");
    let relayed_ids = relayed.0.correlation.as_ref().expect("a message of a turn");
    assert_eq!(
        relayed_ids.turn_id, first_ids.turn_id,
        "the message belongs to the first turn"
    );
    assert_eq!(relayed_ids.correlation_id, first_ids.correlation_id);
    let second_ids = second_turn.correlation.as_ref().unwrap();
    assert_eq!(
        second_ids.trigger_message_id,
        Some(relayed.1.message_id),
        "the second agent's turn names the message that prompted it"
    );
    assert_ne!(
        second_ids.correlation_id, first_ids.correlation_id,
        "ids stay with their agent"
    );
    assert_eq!(second_turn.conversation_id, Some(chain.agents_chat));
    assert!(
        of(records, |payload| match payload {
            Payload::MessageSent(sent) => Some(sent),
            _ => None,
        })
        .iter()
        .filter(|(_, sent)| sent.message_id == chain.prompt)
        .all(|(record, _)| record.correlation.is_none()),
        "the owner's message has no turn"
    );
}

async fn the_second_agents_refused_attempt_permission_provenance_and_mcp_call_are_in_its_turn<
    B: Backend,
>(
    backend: &B,
) {
    let chain = agent_chain(backend).await;
    let records = &chain.records;
    let second_turn = turns(records)[2].0.correlation.clone().unwrap();
    let in_turn = |record: &AuditRecord| {
        record
            .correlation
            .as_ref()
            .is_some_and(|ids| ids.turn_id == second_turn.turn_id)
            && record.actor.id == chain.second_agent
    };

    let refused = of(records, |payload| match payload {
        Payload::ActionTaken(action) => Some(action),
        _ => None,
    });
    let attempt = refused
        .iter()
        .find(|(_, action)| action.outcome == ActionOutcome::Refused)
        .expect("the refused attempt is recorded");
    assert!(in_turn(attempt.0));
    assert_eq!(
        attempt.1.reason.as_ref().map(Label::as_str),
        Some("not_allowed_by_owner")
    );
    let permission = of(records, |payload| match payload {
        Payload::PermissionDecided(decided) => Some(decided),
        _ => None,
    });
    assert!(in_turn(permission[0].0));
    assert_eq!(permission[0].1.decision, PermissionDecision::Allowed);
    assert_eq!(permission[0].1.approver, Some(chain.owner));
    assert!(permission[0].1.opened_at.is_some());
    let mcp = of(records, |payload| match payload {
        Payload::McpCall(call) => Some(call),
        _ => None,
    });
    assert!(in_turn(mcp[0].0));
    assert_eq!(mcp[0].1.destination.as_str(), "api.example.com:8443");
    assert_eq!(mcp[0].1.correlation, CorrelationQuality::Exact);
    let started = turns(records)[2].1;
    let provenance = started
        .provenance
        .as_ref()
        .expect("the turn names its software");
    assert_eq!(
        (
            provenance.backend_name.as_str(),
            provenance.bridge_version.as_ref().map(Label::as_str)
        ),
        ("coda", Some("0.9.0"))
    );
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_request_is_followable_from_the_owner_through_both_agents,
        the_second_agents_refused_attempt_permission_provenance_and_mcp_call_are_in_its_turn,
    ]
}
