//! Reading lines, and expiring a person's lines.

use super::*;
use crate::hot::query::{ActorRole, Matcher, hot_lines};
use crate::hot::{HotMaintenance, HotReader, HotWriter, Query};

const ALICE: u128 = 1;
const BOB: u128 = 2;
const CAROL: u128 = 3;
const FIRST: u128 = 101;
const SECOND: u128 = 102;

/// Three days of lines like the integration fixture: people, two conversations, a join and a leave.
fn days() -> Vec<(&'static str, Vec<HotLine>)> {
    let mut one = Chain::new("2026-12-20");
    let mut two = Chain::new("2026-12-21");
    let mut three = Chain::new("2026-12-22");
    vec![
        (
            "2026-12-20",
            vec![
                one.push(ALICE, Some(FIRST), Some(&[ALICE, BOB])),
                one.push(BOB, Some(FIRST), None),
                one.push(CAROL, None, None),
            ],
        ),
        (
            "2026-12-21",
            vec![
                two.push(BOB, Some(SECOND), Some(&[BOB, CAROL])),
                two.push(ALICE, Some(FIRST), None),
                two.push(ALICE, Some(FIRST), Some(&[ALICE])),
            ],
        ),
        (
            "2026-12-22",
            vec![
                three.push(BOB, Some(FIRST), None),
                three.push(CAROL, Some(SECOND), None),
                three.push(ALICE, Some(SECOND), Some(&[BOB, CAROL, ALICE])),
            ],
        ),
    ]
}

fn query(
    from: &str,
    to: &str,
    conversation: Option<u128>,
    actor: Option<(u128, ActorRole)>,
) -> Query {
    Query {
        from: day(from),
        to: day(to),
        conversation: conversation.map(id),
        actor: actor.map(|(actor, role)| (id(actor), role)),
    }
}

/// What the matcher selects from the lines of the queried days: the archive's answer.
fn oracle(all: &[(&str, Vec<HotLine>)], query: &Query) -> Vec<String> {
    let mut matcher = Matcher::new(query);
    let lines = all.iter().flat_map(|(_, lines)| lines);
    let lines = lines.filter(|line| line.day >= query.from && line.day <= query.to);
    let decided =
        lines.filter(|line| matcher.accept(&push_audit::decode_line(&line.text).unwrap()));
    decided.map(|line| line.text.clone()).collect()
}

async fn loaded_hot() -> (TableHot, Vec<DayLock>, Vec<(&'static str, Vec<HotLine>)>) {
    let (_, hot) = rig();
    let all = days();
    let mut locks = Vec::new();
    for (target, lines) in &all {
        locks.push(load(&hot, target, lines).await);
    }
    (hot, locks, all)
}

#[tokio::test]
async fn every_query_selects_what_the_matcher_selects_from_all_lines() {
    let (hot, _locks, all) = loaded_hot().await;
    let (from, to) = ("2026-12-20", "2026-12-22");
    let queries = [
        query(from, to, None, None),
        query(from, to, Some(FIRST), None),
        query(from, to, Some(SECOND), None),
        query(from, to, None, Some((ALICE, ActorRole::Author))),
        query(from, to, None, Some((BOB, ActorRole::Member))),
        query(from, to, None, Some((CAROL, ActorRole::Both))),
        query(from, to, None, Some((CAROL, ActorRole::Author))),
        query(
            "2026-12-21",
            "2026-12-22",
            None,
            Some((BOB, ActorRole::Member)),
        ),
        query(
            "2026-12-22",
            "2026-12-22",
            Some(FIRST),
            Some((BOB, ActorRole::Both)),
        ),
        query(
            "2026-12-20",
            "2026-12-21",
            Some(FIRST),
            Some((ALICE, ActorRole::Member)),
        ),
    ];

    for query in queries {
        let found = hot_lines(&hot, &query).await.unwrap();

        assert!(!found.is_empty(), "{query:?}");
        assert_eq!(found, oracle(&all, &query), "{query:?}");
    }
}

#[tokio::test]
async fn candidates_come_in_day_shard_and_sequence_order_without_repeats() {
    let (hot, _locks, all) = loaded_hot().await;

    let found = hot
        .candidates(&query("2026-12-20", "2026-12-22", None, None))
        .await
        .unwrap();

    let texts: Vec<String> = found.into_iter().map(|line| line.text).collect();
    let written: Vec<String> = all
        .iter()
        .flat_map(|(_, lines)| lines.iter().map(|line| line.text.clone()))
        .collect();
    assert_eq!(texts, written);
}

#[tokio::test]
async fn the_lines_of_a_day_come_in_sequence_order_and_a_missing_day_has_none() {
    let (hot, _locks, all) = loaded_hot().await;
    let (target, lines) = &all[1];

    let found = hot.day_lines(day(target), 0).await.unwrap();

    let written: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
    assert_eq!(found, written);
    assert!(hot.day_lines(day(target), 1).await.unwrap().is_empty());
    assert!(
        hot.day_lines(day("2026-01-01"), 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_line_of_a_dead_generation_is_never_read() {
    let (hot, _locks, all) = loaded_hot().await;
    let target = day("2026-12-21");
    hot.reset_day(target).await.unwrap();

    let found = hot
        .candidates(&query(
            "2026-12-21",
            "2026-12-21",
            None,
            Some((ALICE, ActorRole::Both)),
        ))
        .await
        .unwrap();
    let again = hot
        .candidates(&query("2026-12-21", "2026-12-21", Some(SECOND), None))
        .await
        .unwrap();

    assert!(found.is_empty() && again.is_empty());
    assert_eq!(
        hot.day_lines(day("2026-12-20"), 0).await.unwrap().len(),
        all[0].1.len()
    );
}

#[tokio::test]
async fn a_reference_that_cannot_be_resolved_is_unreadable() {
    let (_, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let line = chain.push(ALICE, Some(FIRST), None);
    let big = HotLine {
        text: "x".repeat(70_000),
        ..line
    }
    .within("days/0/missing", 0);
    hot.insert(&[big]).await.unwrap();

    let error = hot.day_lines(day("2026-12-20"), 0).await.unwrap_err();

    assert!(
        matches!(error, crate::hot::HotError::Archive(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn expiring_a_person_deletes_the_lines_they_wrote_in_every_generation_and_keeps_member_entries()
 {
    let (hot, _locks, all) = loaded_hot().await;
    let before = day("2026-12-22");
    let authored: usize = all[..2]
        .iter()
        .flat_map(|(_, lines)| lines)
        .filter(|line| line.actor_id == id(ALICE))
        .count();

    let removed = hot.expire_subject(id(ALICE), before).await.unwrap();

    assert_eq!(removed, authored as u64);
    let mine = query(
        "2026-12-20",
        "2026-12-22",
        None,
        Some((ALICE, ActorRole::Author)),
    );
    let left = hot_lines(&hot, &mine).await.unwrap();
    assert_eq!(
        left.len(),
        1,
        "the line of the day that is not before is kept"
    );
    let as_member = query(
        "2026-12-20",
        "2026-12-22",
        None,
        Some((ALICE, ActorRole::Member)),
    );
    let members = hot_lines(&hot, &as_member).await.unwrap();
    assert!(!members.is_empty());
    assert_eq!(hot.expire_subject(id(ALICE), before).await.unwrap(), 0);
}
