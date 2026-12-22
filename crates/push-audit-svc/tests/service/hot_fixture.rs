//! Three finalized days in memory stores, with people, an agent, two conversations, a join and
//! a leave, for the tests that load, query and prune them.

use push_audit::record::{Actor, ActorKind, AuditRecord, Member};
use push_audit_svc::archive::Queued;
use uuid::Uuid;

use crate::common::{Memory, at, day, memory, record, resume};

pub const ALICE: u128 = 1;
pub const BOB: u128 = 2;
pub const CAROL: u128 = 3;
pub const AGENT: u128 = 4;
pub const FIRST: u128 = 101;
pub const SECOND: u128 = 102;

pub struct Fixture {
    pub memory: Memory,
    /// How many records each day holds.
    pub counts: [usize; 3],
}

fn person(number: u128) -> Member {
    Member {
        id: Uuid::from_u128(number),
        kind: ActorKind::Person,
        role: None,
    }
}

/// A record of `actor` in `conversation`, with the members listed when given.
fn event(actor: Actor, conversation: Option<u128>, members: Option<&[u128]>) -> AuditRecord {
    AuditRecord {
        actor,
        conversation_id: conversation.map(Uuid::from_u128),
        members_at_time: members.map(|members| members.iter().copied().map(person).collect()),
        ..record(ALICE)
    }
}

fn who(number: u128) -> Actor {
    Actor::person(Uuid::from_u128(number))
}

fn queue(first: i64, records: Vec<AuditRecord>) -> Vec<Queued> {
    (first..)
        .zip(records)
        .map(|(id, record)| Queued { id, record })
        .collect()
}

/// 2026-12-20 to 2026-12-22, finalized, and 2026-12-23 open.
pub async fn finalized_days() -> Fixture {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let mut archive = resume(&memory.stores, &mut ledger, "2026-12-20", 1).await;
    let days = [
        vec![
            event(who(ALICE), Some(FIRST), Some(&[ALICE, BOB])),
            event(who(BOB), Some(FIRST), None),
            event(
                Actor::agent(Uuid::from_u128(AGENT), Uuid::from_u128(ALICE)),
                Some(FIRST),
                None,
            ),
            event(Actor::service(), None, None),
        ],
        vec![
            event(who(BOB), Some(SECOND), Some(&[BOB, CAROL])),
            event(who(ALICE), Some(FIRST), None),
            event(who(ALICE), Some(FIRST), Some(&[ALICE])),
        ],
        vec![
            event(who(BOB), Some(FIRST), None),
            event(who(CAROL), Some(SECOND), None),
            event(who(ALICE), Some(SECOND), Some(&[BOB, CAROL, ALICE])),
            event(who(BOB), Some(SECOND), None),
        ],
    ];
    let mut counts = [0; 3];
    let mut next_id = 1;
    for (index, records) in days.into_iter().enumerate() {
        let text = format!("2026-12-{}", 20 + index);
        archive.roll(&mut ledger, day(&text)).await.unwrap();
        counts[index] = records.len();
        let batch = queue(next_id, records);
        next_id += i64::try_from(batch.len()).unwrap();
        archive
            .append(batch, at(&format!("{text}T10:00:00Z")))
            .await
            .unwrap();
    }
    archive.roll(&mut ledger, day("2026-12-23")).await.unwrap();
    Fixture { memory, counts }
}
