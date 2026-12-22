//! A request that passes from an owner through one agent to another, drained into the
//! archive and exported by conversation and by actor, from the hot store and from the archive.
//! The records come from the service itself (`push_testkit::agent_chain`).

use std::sync::Arc;

use push_audit::decode_line;
use push_audit::record::agent::{ActionOutcome, PermissionDecision, TurnPhase};
use push_audit::record::{AuditRecord, Payload};
use push_audit_svc::archive::Queued;
use push_audit_svc::hot::archive_query::scan;
use push_audit_svc::hot::query::ActorRole;
use push_audit_svc::hot::{HotReader, Query};
use push_domain::InMemoryStore;
use push_testkit::{Backend, SECRETS, agent_chain};
use uuid::Uuid;

use crate::common::{Memory, at, day, memory, resume};
use crate::export_source::{FakeHot, exported, hot_of};

#[derive(Clone, Copy)]
struct InMemory;

impl Backend for InMemory {
    type Store = InMemoryStore;

    async fn store(&self) -> InMemoryStore {
        InMemoryStore::new()
    }
}

/// The chain's records, chained into the archive and finalized on the day they were made.
pub(crate) async fn archived(records: &[AuditRecord]) -> Memory {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-01-01", 1).await;
    archive.roll(&mut ledger, day("2026-01-01")).await.unwrap();
    let queued = (1..)
        .zip(records.iter().cloned())
        .map(|(id, record)| Queued { id, record })
        .collect();
    archive
        .append(queued, at("2026-01-01T13:00:00Z"))
        .await
        .unwrap();
    archive.roll(&mut ledger, day("2026-01-02")).await.unwrap();
    memory
}

pub(crate) fn query(conversation: Option<Uuid>, actor: Option<(Uuid, ActorRole)>) -> Query {
    Query {
        from: day("2026-01-01"),
        to: day("2026-01-01"),
        conversation,
        actor,
    }
}

/// What an export of `query` gives from the hot store and from the archive alone: the same
/// lines, and the records in them.
pub(crate) async fn exports(memory: &Memory, query: &Query) -> (Vec<String>, Vec<AuditRecord>) {
    let hot: Arc<dyn HotReader> = Arc::new(hot_of(memory, &["2026-01-01"]).await);
    let mut ledger = memory.ledger.clone();
    let scanned = scan(&memory.stores, &mut ledger, 0, query).await.unwrap();
    let (from_hot, _) = exported(memory, hot, query).await;
    let (from_archive, _) = exported(memory, Arc::new(FakeHot::default()), query).await;
    assert!(!scanned.is_empty(), "{query:?}");
    assert_eq!(from_hot, scanned, "hot, {query:?}");
    assert_eq!(from_archive, scanned, "archive, {query:?}");
    let records = from_hot
        .iter()
        .map(|line| decode_line(line).unwrap().record)
        .collect();
    (from_hot, records)
}

fn payloads(records: &[AuditRecord]) -> Vec<&Payload> {
    records
        .iter()
        .map(|record| match &record.body {
            push_audit::record::Body::Plain(payload) => payload,
            push_audit::record::Body::Sealed(_) => panic!("a sealed record"),
        })
        .collect()
}

#[tokio::test]
async fn a_request_is_followable_through_the_exports_by_conversation_and_by_actor() {
    let chain = agent_chain(&InMemory).await;
    let memory = archived(&chain.records).await;

    let (_, between_agents) = exports(&memory, &query(Some(chain.agents_chat), None)).await;
    let (_, of_first) = exports(
        &memory,
        &query(None, Some((chain.first_agent, ActorRole::Author))),
    )
    .await;

    let second_turn = between_agents
        .iter()
        .find(|record| {
            matches!(payloads(std::slice::from_ref(record))[0],
                Payload::TurnChanged(turn) if turn.phase == TurnPhase::Started)
        })
        .expect("the second agent's turn is in its conversation");
    let relayed = between_agents
        .iter()
        .find(|record| {
            matches!(payloads(std::slice::from_ref(record))[0],
            Payload::MessageSent(sent) if sent.message_id == chain.relayed)
        })
        .expect("the message that prompted it is in the same export");
    let trigger = second_turn.correlation.as_ref().unwrap().trigger_message_id;
    assert_eq!(trigger, Some(chain.relayed));
    let relayed_turn = relayed.correlation.as_ref().unwrap().turn_id;
    let first_turn = of_first
        .iter()
        .find(|record| {
            matches!(payloads(std::slice::from_ref(record))[0],
                Payload::TurnChanged(turn) if turn.phase == TurnPhase::Started)
        })
        .expect("the first agent's turn is in its own export");
    let first_ids = first_turn.correlation.as_ref().unwrap();
    assert_eq!(
        first_ids.turn_id, relayed_turn,
        "the message names the turn that sent it"
    );
    assert_eq!(
        first_ids.trigger_message_id,
        Some(chain.prompt),
        "back to the owner's message"
    );
}

#[tokio::test]
async fn the_second_agents_export_holds_its_refusal_its_permission_provenance_and_mcp_call() {
    let chain = agent_chain(&InMemory).await;
    let memory = archived(&chain.records).await;

    let (_, records) = exports(
        &memory,
        &query(None, Some((chain.second_agent, ActorRole::Author))),
    )
    .await;

    let kinds = payloads(&records);
    assert!(kinds.iter().any(|payload| matches!(payload,
        Payload::ActionTaken(action) if action.outcome == ActionOutcome::Refused
            && action.reason.as_ref().map(push_audit::Label::as_str) == Some("not_allowed_by_owner"))));
    assert!(kinds.iter().any(|payload| matches!(payload,
        Payload::PermissionDecided(decided) if decided.decision == PermissionDecision::Allowed)));
    assert!(kinds.iter().any(|payload| matches!(payload,
        Payload::McpCall(call) if call.destination.as_str() == "api.example.com:8443")));
    assert!(kinds.iter().any(|payload| matches!(payload,
        Payload::TurnChanged(turn) if turn.provenance.as_ref().is_some_and(|software|
            software.backend_name.as_str() == "coda"))));
}

#[tokio::test]
async fn no_secret_of_the_table_is_in_any_export() {
    let chain = agent_chain(&InMemory).await;
    let memory = archived(&chain.records).await;
    let queries = [
        query(None, None),
        query(Some(chain.agents_chat), None),
        query(None, Some((chain.second_agent, ActorRole::Author))),
    ];

    for query in queries {
        let (lines, _) = exports(&memory, &query).await;
        let package = lines.join("\n");
        for (_, fragment) in SECRETS {
            assert!(!package.contains(fragment), "{fragment} in {query:?}");
        }
    }
    let (lines, _) = exports(&memory, &query(None, None)).await;
    assert!(
        lines.join("\n").contains("[redacted]"),
        "the redaction is visible"
    );
}
