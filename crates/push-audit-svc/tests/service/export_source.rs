//! The export reads each day from the hot store or the archive, with the same lines either way,
//! and reports what it cannot give.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use push_audit::record::Day;
use push_audit_svc::export::facts;
use push_audit_svc::export::plan::{DayRange, plan};
use push_audit_svc::export::report::DayReport;
use push_audit_svc::export::source::{Combined, DaySource};
use push_audit_svc::hot::archive_query::scan;
use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::hot::query::{ActorRole, Matcher};
use push_audit_svc::hot::{HotError, HotLine, HotReader, LoadedDay, Query};
use uuid::Uuid;

use crate::common::{Memory, day, finalized_day};
use crate::hot_fixture::{ALICE, BOB, CAROL, Fixture, finalized_days};
use crate::hot_world::HotWorld;

/// A hot store in memory: whole days of lines and the markers of the loaded ones.
#[derive(Default)]
pub struct FakeHot {
    pub lines: BTreeMap<Day, Vec<String>>,
    pub loaded: Vec<LoadedDay>,
    /// Fails to say which days it loaded, as a store that is down does.
    pub down: bool,
}

#[async_trait]
impl HotReader for FakeHot {
    async fn candidates(&self, _: &Query) -> Result<Vec<HotLine>, HotError> {
        Err(HotError::Disabled)
    }

    async fn day_lines(&self, day: Day, _: u32) -> Result<Vec<String>, HotError> {
        self.lines
            .get(&day)
            .cloned()
            .ok_or_else(|| HotError::Unreadable("no such day".into()))
    }

    async fn loaded_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError> {
        if self.down {
            return Err(HotError::Unreadable("down".into()));
        }
        let within = |loaded: &&LoadedDay| from <= loaded.day && loaded.day <= to;
        Ok(self.loaded.iter().filter(within).copied().collect())
    }
}

/// The days of the fixture as a hot store that loaded all of them.
async fn loaded_hot(fixture: &Fixture) -> FakeHot {
    hot_of(&fixture.memory, &["2026-12-20", "2026-12-21", "2026-12-22"]).await
}

/// The finalized days of memory as a hot store that loaded them.
pub async fn hot_of(memory: &Memory, days: &[&str]) -> FakeHot {
    let mut hot = FakeHot::default();
    let mut ledger = memory.ledger.clone();
    for text in days {
        let text = *text;
        let archived = finalized_day(&memory.stores, &mut ledger, day(text))
            .await
            .unwrap();
        let lines = archived
            .objects
            .iter()
            .flat_map(|object| object.text.lines().map(str::to_string))
            .collect();
        hot.lines.insert(day(text), lines);
        hot.loaded.push(LoadedDay {
            day: day(text),
            shard: 0,
            manifest: archived.manifest.hash(),
            records: archived.manifest.records,
            rehydrated_until: None,
        });
    }
    hot
}

pub fn query(from: &str, to: &str, actor: Option<(u128, ActorRole)>) -> Query {
    Query {
        from: day(from),
        to: day(to),
        conversation: None,
        actor: actor.map(|(actor, role)| (Uuid::from_u128(actor), role)),
    }
}

/// What an export of `query` gives: the lines and the report of each day.
pub async fn exported(
    memory: &Memory,
    hot: Arc<dyn HotReader>,
    query: &Query,
) -> (Vec<String>, Vec<DayReport>) {
    let mut ledger = memory.ledger.clone();
    let range = DayRange {
        from: query.from,
        to: query.to,
    };
    let today = day("2026-12-23");
    let facts = facts::collect(&mut ledger, hot.as_ref(), 0, range, today)
        .await
        .unwrap();
    let plans = plan(range, &facts);
    let mut source = Combined::new(memory.stores.clone(), Box::new(ledger), hot, 0);
    let mut matcher = Matcher::new(query);
    let (mut lines, mut reports) = (Vec::new(), Vec::new());
    for planned in &plans {
        let outcome = source.day(planned, &mut matcher).await.unwrap();
        lines.extend(outcome.lines);
        reports.push(outcome.report);
    }
    (lines, reports)
}

#[tokio::test]
async fn hot_and_archive_exports_give_the_same_lines_as_the_archive_scan() {
    let fixture = finalized_days().await;
    let hot = Arc::new(loaded_hot(&fixture).await);
    let queries = [
        query("2026-12-20", "2026-12-22", None),
        query("2026-12-20", "2026-12-22", Some((ALICE, ActorRole::Author))),
        query("2026-12-20", "2026-12-22", Some((BOB, ActorRole::Member))),
        query("2026-12-21", "2026-12-22", Some((CAROL, ActorRole::Both))),
    ];

    for query in queries {
        let mut ledger = fixture.memory.ledger.clone();
        let scanned = scan(&fixture.memory.stores, &mut ledger, 0, &query)
            .await
            .unwrap();
        let (from_hot, reports) = exported(&fixture.memory, hot.clone(), &query).await;
        let (from_archive, _) =
            exported(&fixture.memory, Arc::new(FakeHot::default()), &query).await;

        assert!(!scanned.is_empty(), "{query:?}");
        assert_eq!(from_hot, scanned, "{query:?}");
        assert_eq!(from_archive, scanned, "{query:?}");
        assert!(reports.iter().all(|report| report.source == "hot"));
    }
}

#[tokio::test]
async fn a_tampered_hot_line_falls_back_to_the_archive_and_is_noted() {
    let fixture = finalized_days().await;
    let mut hot = loaded_hot(&fixture).await;
    let tampered = hot.lines.get_mut(&day("2026-12-21")).unwrap();
    tampered[1] = tampered[1].replace("opted_out", "opted_oux");
    let query = query("2026-12-20", "2026-12-22", None);
    let mut ledger = fixture.memory.ledger.clone();
    let scanned = scan(&fixture.memory.stores, &mut ledger, 0, &query)
        .await
        .unwrap();

    let (lines, reports) = exported(&fixture.memory, Arc::new(hot), &query).await;

    assert_eq!(lines, scanned);
    assert_eq!(reports[0].source, "hot");
    assert_eq!(reports[1].source, "archive");
    assert_eq!(reports[1].notes, ["hot_failed_verification"]);
    assert_eq!(reports[2].source, "hot");
}

#[tokio::test]
async fn a_marker_for_another_manifest_reads_the_archive_and_is_noted() {
    let fixture = finalized_days().await;
    let mut hot = loaded_hot(&fixture).await;
    hot.loaded[0].manifest = push_audit::Hash::of(&[b"another"]);
    let query = query("2026-12-20", "2026-12-20", None);

    let (lines, reports) = exported(&fixture.memory, Arc::new(hot), &query).await;

    assert_eq!(lines.len(), fixture.counts[0]);
    assert_eq!(reports[0].source, "archive");
    assert_eq!(reports[0].notes, ["hot_mismatch"]);
}

#[tokio::test]
async fn days_that_cannot_be_given_are_reported_as_gaps() {
    let fixture = finalized_days().await;
    let query = query("2026-12-19", "2026-12-23", None);

    let (lines, reports) = exported(&fixture.memory, Arc::new(FakeHot::default()), &query).await;

    let sources: Vec<_> = reports.iter().map(|report| report.source).collect();
    assert_eq!(sources, ["gap", "archive", "archive", "archive", "open"]);
    assert_eq!(reports[0].gap, Some("before_chain"));
    assert_eq!(reports[4].notes, ["hot_unavailable"]);
    assert_eq!(lines.len(), fixture.counts.iter().sum::<usize>());
    assert!(reports[0].is_complete() && !reports[4].is_complete());
}

#[tokio::test]
async fn a_day_whose_archive_objects_are_gone_is_a_gap_that_names_the_problem() {
    let fixture = finalized_days().await;
    let mut names = fixture
        .memory
        .stores
        .locked
        .list("days/0/2026-12-21")
        .await
        .unwrap();
    use object_store::ObjectStoreExt;
    let victim = names.pop().unwrap();
    fixture
        .memory
        .locked
        .delete(&object_store::path::Path::from(victim))
        .await
        .unwrap();
    let query = query("2026-12-20", "2026-12-22", None);

    let (_, reports) = exported(&fixture.memory, Arc::new(FakeHot::default()), &query).await;

    assert_eq!(reports[0].source, "archive");
    assert_eq!(reports[1].source, "gap");
    assert_eq!(reports[1].gap, Some("unverified"));
    assert!(reports[1].problems.is_some());
    assert_eq!(reports[2].source, "archive");
}

#[tokio::test]
async fn an_export_from_the_postgres_hot_store_equals_the_archive_scan() {
    let fixture = finalized_days().await;
    let world = HotWorld::new().await;
    let limits = Limits {
        days: 5,
        max_bytes: None,
    };
    let keeper = Keeper::new(world.hot().await, limits, std::time::Duration::ZERO, 0);
    let mut ledger = fixture.memory.ledger.clone();
    let stores = &fixture.memory.stores;
    keeper
        .tick(&mut ledger, stores, day("2026-12-23"))
        .await
        .unwrap();
    let hot = world.hot().await.reader();
    let queries = [
        query("2026-12-20", "2026-12-22", None),
        query("2026-12-20", "2026-12-22", Some((BOB, ActorRole::Member))),
        query("2026-12-21", "2026-12-22", Some((ALICE, ActorRole::Both))),
    ];

    for query in queries {
        let scanned = scan(stores, &mut ledger, 0, &query).await.unwrap();

        let (lines, reports) = exported(&fixture.memory, hot.clone(), &query).await;

        assert_eq!(lines, scanned, "{query:?}");
        assert!(
            reports.iter().all(|report| report.source == "hot"),
            "{reports:?}"
        );
    }
}

#[tokio::test]
async fn an_open_day_gives_what_the_hot_store_holds_so_far_and_is_never_complete() {
    let fixture = finalized_days().await;
    let mut hot = loaded_hot(&fixture).await;
    let partial: Vec<String> = hot.lines[&day("2026-12-22")][..2].to_vec();
    hot.lines.insert(day("2026-12-23"), partial);
    let query = query("2026-12-22", "2026-12-23", None);

    let (lines, reports) = exported(&fixture.memory, Arc::new(hot), &query).await;

    assert_eq!(reports[1].source, "open");
    assert_eq!(reports[1].records, 2);
    assert!(reports[1].notes.is_empty() && !reports[1].is_complete());
    assert_eq!(lines.len(), fixture.counts[2] + 2);
}

#[tokio::test]
async fn an_open_day_with_an_unreadable_line_gives_nothing_and_says_so() {
    let fixture = finalized_days().await;
    let mut hot = loaded_hot(&fixture).await;
    hot.lines
        .insert(day("2026-12-23"), vec!["not a record line".into()]);
    let query = query("2026-12-23", "2026-12-23", None);

    let (lines, reports) = exported(&fixture.memory, Arc::new(hot), &query).await;

    assert!(lines.is_empty());
    assert_eq!(reports[0].notes, ["hot_unavailable"]);
}

#[tokio::test]
async fn a_hot_store_that_cannot_say_what_it_loaded_is_left_out() {
    let fixture = finalized_days().await;
    let down = FakeHot {
        down: true,
        ..loaded_hot(&fixture).await
    };
    let query = query("2026-12-20", "2026-12-22", None);

    let (lines, reports) = exported(&fixture.memory, Arc::new(down), &query).await;

    assert!(reports.iter().all(|report| report.source == "archive"));
    assert_eq!(lines.len(), fixture.counts.iter().sum::<usize>());
}

#[tokio::test]
async fn a_hot_store_that_is_off_is_left_out_too() {
    let fixture = finalized_days().await;
    let off = push_audit_svc::hot::Hot::none().reader();
    let query = query("2026-12-20", "2026-12-23", None);

    let (_, reports) = exported(&fixture.memory, off, &query).await;

    let sources: Vec<_> = reports.iter().map(|report| report.source).collect();
    assert_eq!(sources, ["archive", "archive", "archive", "open"]);
}
