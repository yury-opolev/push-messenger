use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, ActorKind, AuditRecord, Body, Member, Payload, RecordVersion};
use push_audit::{ChainedRecord, Hash};

use super::*;

fn id(number: u128) -> Uuid {
    Uuid::from_u128(number)
}

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

/// A record of `actor` on `day_text`, in `conversation`, with a member list when given.
fn chained(
    day_text: &str,
    actor: Actor,
    conversation: Option<u128>,
    members: Option<&[u128]>,
) -> ChainedRecord {
    let at = format!("{day_text}T09:00:00Z").parse().unwrap();
    ChainedRecord {
        v: RecordVersion,
        day: day(day_text),
        shard: 0,
        seq: 1,
        recorded_at: at,
        prev_hash: Hash::ZERO,
        hash: Hash::ZERO,
        record: AuditRecord {
            id: Uuid::now_v7(),
            occurred_at: at,
            client_ts: None,
            actor,
            conversation_id: conversation.map(id),
            members_at_time: members.map(|members| {
                members
                    .iter()
                    .map(|member| Member {
                        id: id(*member),
                        kind: ActorKind::Person,
                        role: None,
                    })
                    .collect()
            }),
            correlation: None,
            config_version: "0".repeat(64),
            policy_version: None,
            body: Body::Plain(Payload::OptOutChanged(OptOutChanged {
                subject: id(1),
                opted_out: true,
            })),
        },
    }
}

fn query(actor: Option<(u128, ActorRole)>) -> Query {
    Query {
        from: day("2026-12-20"),
        to: day("2026-12-22"),
        conversation: None,
        actor: actor.map(|(actor, role)| (id(actor), role)),
    }
}

fn accepted(query: &Query, records: &[ChainedRecord]) -> Vec<bool> {
    let mut matcher = Matcher::new(query);
    records
        .iter()
        .map(|record| matcher.accept(record))
        .collect()
}

#[test]
fn an_author_matches_only_the_records_that_actor_made() {
    let records = [
        chained("2026-12-20", Actor::person(id(1)), None, None),
        chained("2026-12-20", Actor::person(id(2)), None, None),
    ];

    let author = query(Some((1, ActorRole::Author)));

    assert_eq!(accepted(&author, &records), [true, false]);
}

#[test]
fn a_member_matches_a_conversation_from_the_list_that_names_them_until_one_that_does_not() {
    let records = [
        chained("2026-12-20", Actor::person(id(9)), Some(7), Some(&[9])),
        chained("2026-12-20", Actor::person(id(9)), Some(7), None),
        chained("2026-12-21", Actor::person(id(9)), Some(7), Some(&[9, 1])),
        chained("2026-12-21", Actor::person(id(9)), Some(7), None),
        chained("2026-12-22", Actor::person(id(9)), Some(7), Some(&[9])),
        chained("2026-12-22", Actor::person(id(9)), Some(8), None),
    ];

    let member = query(Some((1, ActorRole::Member)));

    assert_eq!(
        accepted(&member, &records),
        [false, false, true, true, false, false]
    );
}

#[test]
fn both_matches_what_an_author_or_a_member_matches() {
    let records = [
        chained("2026-12-20", Actor::person(id(1)), None, None),
        chained("2026-12-21", Actor::person(id(9)), Some(7), Some(&[1])),
        chained("2026-12-21", Actor::person(id(9)), None, None),
    ];

    let both = query(Some((1, ActorRole::Both)));

    assert_eq!(accepted(&both, &records), [true, true, false]);
}

#[test]
fn a_conversation_filter_and_the_day_bounds_apply_before_the_actor() {
    let records = [
        chained("2026-12-19", Actor::person(id(1)), Some(7), None),
        chained("2026-12-20", Actor::person(id(1)), Some(7), None),
        chained("2026-12-22", Actor::person(id(1)), Some(8), None),
        chained("2026-12-22", Actor::person(id(2)), Some(7), None),
        chained("2026-12-23", Actor::person(id(1)), Some(7), None),
    ];
    let in_conversation = Query {
        conversation: Some(id(7)),
        ..query(None)
    };

    assert_eq!(
        accepted(&in_conversation, &records),
        [false, true, false, true, false]
    );
}

#[test]
fn the_service_actor_matches_no_person() {
    let records = [chained("2026-12-20", Actor::service(), None, None)];

    let author = Query {
        actor: Some((Uuid::nil(), ActorRole::Author)),
        ..query(None)
    };

    assert_eq!(accepted(&author, &records), [false]);
}
