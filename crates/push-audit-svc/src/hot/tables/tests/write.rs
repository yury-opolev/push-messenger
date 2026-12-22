//! Writing lines.

use super::*;
use crate::hot::tables::layout::{Month, month_tables};
use crate::hot::tables::store::{Filter, TableStore};
use crate::hot::{HotMaintenance, HotWriter, Origin};

async fn rows(
    tables: &MemoryTables,
    which: usize,
    target: &str,
) -> Vec<crate::hot::tables::store::Entity> {
    let [conversations, actors] = month_tables(Month::of(day(target)));
    let table = [conversations, actors][which].clone();
    tables.query(&table, &Filter::new()).await.unwrap()
}

#[tokio::test]
async fn inserting_a_line_twice_stores_it_once() {
    let (tables, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let lines = [
        chain.push(1, Some(101), None),
        chain.push(2, Some(101), None),
    ];
    hot.ensure_days(day("2026-12-20"), day("2026-12-20"))
        .await
        .unwrap();

    hot.insert(&lines).await.unwrap();
    hot.insert(&lines).await.unwrap();

    let stored = rows(&tables, 0, "2026-12-20").await;
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].text("Line"), Some(lines[0].text.as_str()));
    assert_eq!(stored[0].text("Kind"), Some(lines[0].kind.as_str()));
}

#[tokio::test]
async fn a_snapshot_is_indexed_for_its_author_and_each_member() {
    let (tables, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let lines = [
        chain.push(1, Some(101), Some(&[1, 2, 3])),
        chain.push(2, Some(101), None),
    ];

    hot.insert(&lines).await.unwrap();

    let index = rows(&tables, 1, "2026-12-20").await;
    let keys: Vec<String> = index
        .iter()
        .map(|entry| format!("{}|{}", &entry.partition[..36], entry.row))
        .collect();
    let conversation = id(101);
    let expected = [
        format!("{}|0000_a_{conversation}", id(1)),
        format!("{}|0000_m_{conversation}", id(1)),
        format!("{}|0000_m_{conversation}", id(2)),
        format!("{}|0000_a_{conversation}", id(2)),
        format!("{}|0000_m_{conversation}", id(3)),
    ];
    for key in expected {
        assert!(keys.contains(&key), "{key} in {keys:?}");
    }
    assert_eq!(index.len(), 5);
}

#[tokio::test]
async fn a_line_over_64_kib_is_a_reference_with_an_origin_and_left_out_without() {
    let (tables, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let big = |line: HotLine| HotLine {
        text: "x".repeat(70_000),
        ..line
    };
    let known = big(chain.push(1, Some(101), None)).within("days/0/part-1", 7);
    let unknown = big(chain.push(2, Some(102), None));

    hot.insert(&[known.clone(), unknown]).await.unwrap();

    let stored = rows(&tables, 0, "2026-12-20").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].text("Ref"), Some("days/0/part-1\n7"));
    assert_eq!(stored[0].text("Line"), None);
    assert_eq!(stored[0].text("Sha").map(str::len), Some(64));
    assert_eq!(stored[0].number("Size"), Some(70_000));
    assert_eq!(
        known.origin,
        Some(Origin {
            object: "days/0/part-1".into(),
            index: 7
        })
    );
}

#[tokio::test]
async fn many_lines_in_one_conversation_are_written_in_transactions_of_at_most_100() {
    let (tables, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let lines: Vec<HotLine> = (0..250).map(|_| chain.push(1, Some(101), None)).collect();

    hot.insert(&lines).await.unwrap();
    hot.insert(&lines[..120]).await.unwrap();

    assert_eq!(rows(&tables, 0, "2026-12-20").await.len(), 250);
    assert_eq!(rows(&tables, 1, "2026-12-20").await.len(), 1);
}

#[tokio::test]
async fn a_table_that_went_with_its_month_is_made_again_by_the_next_insert() {
    let (tables, hot) = rig();
    let mut chain = Chain::new("2026-12-20");
    let line = chain.push(1, Some(101), None);
    hot.insert(std::slice::from_ref(&line)).await.unwrap();
    let [conversations, actors] = month_tables(Month::of(day("2026-12-20")));
    tables.delete_table(&conversations).await.unwrap();
    tables.delete_table(&actors).await.unwrap();

    hot.insert(&[line]).await.unwrap();

    assert_eq!(rows(&tables, 0, "2026-12-20").await.len(), 1);
}
