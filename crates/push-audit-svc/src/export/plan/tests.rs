use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn hash(text: &str) -> Hash {
    Hash::of(&[text.as_bytes()])
}

fn range(from: &str, to: &str) -> DayRange {
    DayRange {
        from: day(from),
        to: day(to),
    }
}

fn facts() -> DayFacts {
    DayFacts {
        chain_start: Some(day("2026-12-10")),
        finalized: [
            (day("2026-12-10"), hash("a")),
            (day("2026-12-11"), hash("b")),
            (day("2026-12-12"), hash("c")),
        ]
        .into(),
        hot_marked: [(day("2026-12-11"), hash("b"))].into(),
        hot_enabled: true,
        today: day("2026-12-14"),
    }
}

fn sources(range: DayRange, facts: &DayFacts) -> Vec<Source> {
    plan(range, facts)
        .into_iter()
        .map(|planned| planned.source)
        .collect()
}

#[test]
fn a_day_the_hot_store_loaded_from_the_ledgers_manifest_is_read_from_hot() {
    let planned = plan(range("2026-12-10", "2026-12-12"), &facts());

    assert_eq!(
        planned.iter().map(|day| &day.source).collect::<Vec<_>>(),
        [
            &Source::Archive {
                manifest: hash("a")
            },
            &Source::Hot {
                manifest: hash("b")
            },
            &Source::Archive {
                manifest: hash("c")
            },
        ]
    );
    assert!(planned.iter().all(|day| !day.hot_mismatch));
}

#[test]
fn a_marker_that_differs_from_the_ledger_sends_the_day_to_the_archive_and_is_noted() {
    let mut facts = facts();
    facts.hot_marked.insert(day("2026-12-11"), hash("other"));

    let planned = plan(range("2026-12-11", "2026-12-11"), &facts);

    assert_eq!(
        planned[0].source,
        Source::Archive {
            manifest: hash("b")
        }
    );
    assert!(planned[0].hot_mismatch);
}

#[test]
fn a_store_that_is_off_ignores_markers() {
    let mut facts = facts();
    facts.hot_enabled = false;

    let planned = plan(range("2026-12-11", "2026-12-11"), &facts);

    assert_eq!(
        planned[0].source,
        Source::Archive {
            manifest: hash("b")
        }
    );
    assert!(!planned[0].hot_mismatch);
}

#[test]
fn days_before_the_chain_started_are_gaps() {
    let found = sources(range("2026-12-08", "2026-12-10"), &facts());

    assert_eq!(found[0], Source::Gap(GapReason::BeforeChain));
    assert_eq!(found[1], Source::Gap(GapReason::BeforeChain));
    assert_eq!(
        found[2],
        Source::Archive {
            manifest: hash("a")
        }
    );
}

#[test]
fn an_empty_trail_has_only_gaps_before_the_chain() {
    let facts = DayFacts {
        chain_start: None,
        finalized: BTreeMap::new(),
        hot_marked: BTreeMap::new(),
        hot_enabled: true,
        today: day("2026-12-14"),
    };

    assert_eq!(
        sources(range("2026-12-14", "2026-12-14"), &facts),
        [Source::Gap(GapReason::BeforeChain)]
    );
}

#[test]
fn an_unfinalized_day_before_today_is_a_gap_and_today_is_open() {
    let found = sources(range("2026-12-13", "2026-12-14"), &facts());

    assert_eq!(
        found,
        [Source::Gap(GapReason::NotFinalized), Source::OpenDay]
    );
}

#[test]
fn the_plan_has_one_entry_for_each_day_in_order() {
    let planned = plan(range("2026-12-09", "2026-12-14"), &facts());

    let days: Vec<_> = planned.iter().map(|planned| planned.day).collect();
    assert_eq!(days.len(), 6);
    assert!(days.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_range_counts_its_days_and_refuses_one_that_runs_backwards() {
    assert_eq!(range("2026-12-01", "2026-12-01").day_count(), Some(1));
    assert_eq!(range("2026-12-01", "2026-12-31").day_count(), Some(31));
    assert_eq!(range("2026-12-02", "2026-12-01").day_count(), None);
}
