use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn hash(byte: u8) -> Hash {
    Hash([byte; 32])
}

/// A day of `bytes`, loaded from the manifest `byte`.
fn held(text: &str, bytes: u64, byte: u8) -> HotDay {
    HotDay {
        day: day(text),
        bytes,
        manifest: Some(hash(byte)),
        rehydrated_until: None,
    }
}

/// The manifest the ledger records for a day: the last digit of the day.
fn recorded(day: Day) -> Option<Hash> {
    let digit = day.to_string().bytes().last().unwrap() - b'0';
    Some(hash(digit))
}

const LIMITS: Limits = Limits {
    days: 2,
    max_bytes: None,
};

fn days() -> Vec<HotDay> {
    vec![
        held("2026-12-17", 10, 7),
        held("2026-12-18", 10, 8),
        held("2026-12-19", 10, 9),
        held("2026-12-20", 10, 0),
        held("2026-12-21", 10, 1),
    ]
}

#[test]
fn only_days_older_than_the_days_kept_are_dropped() {
    let plan = prune_plan(&days(), day("2026-12-21"), LIMITS, &recorded);

    assert_eq!(plan, [day("2026-12-17"), day("2026-12-18")]);
}

#[test]
fn the_size_limit_drops_the_oldest_whole_days_until_it_is_met() {
    let limits = Limits {
        days: 30,
        max_bytes: Some(30),
    };

    let plan = prune_plan(&days(), day("2026-12-22"), limits, &recorded);

    assert_eq!(plan, [day("2026-12-17"), day("2026-12-18")]);
}

#[test]
fn today_is_never_dropped_even_when_the_size_limit_asks_for_it() {
    let limits = Limits {
        days: 30,
        max_bytes: Some(0),
    };

    let plan = prune_plan(&days(), day("2026-12-21"), limits, &recorded);

    assert_eq!(plan.last(), Some(&day("2026-12-20")));
}

#[test]
fn the_plan_stops_at_a_day_that_is_not_finalized() {
    let unfinalized = |found: Day| recorded(found).filter(|_| found != day("2026-12-18"));

    let plan = prune_plan(&days(), day("2026-12-21"), LIMITS, &unfinalized);

    assert_eq!(plan, [day("2026-12-17")]);
}

#[test]
fn the_plan_stops_at_a_day_loaded_from_another_manifest_or_not_marked() {
    let mut other = days();
    other[1].manifest = Some(hash(99));
    let mut unmarked = days();
    unmarked[1].manifest = None;

    for held in [other, unmarked] {
        let plan = prune_plan(&held, day("2026-12-21"), LIMITS, &recorded);

        assert_eq!(plan, [day("2026-12-17")]);
    }
}

fn at(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

/// A day loaded back on request, held until `until`. Its manifest is not the ledger's, so
/// a loan that counted as a window day would stop the plan.
fn loan(text: &str, until: &str) -> HotDay {
    HotDay {
        manifest: None,
        bytes: 1000,
        rehydrated_until: Some(at(until)),
        ..held(text, 0, 0)
    }
}

#[test]
fn a_loan_is_neither_counted_nor_a_stopper_for_the_window() {
    let mut held = days();
    held.insert(0, loan("2026-11-01", "2026-12-30T00:00:00Z"));
    let limits = Limits {
        days: 30,
        max_bytes: Some(30),
    };

    let plan = prune_plan(&held, day("2026-12-22"), limits, &recorded);

    assert_eq!(plan, [day("2026-12-17"), day("2026-12-18")]);
}

#[test]
fn only_a_loan_past_its_time_is_dropped() {
    let mut held = days();
    held.insert(0, loan("2026-11-01", "2026-12-21T00:00:00Z"));
    held.insert(1, loan("2026-11-02", "2026-12-23T00:00:00Z"));

    let expired = expired_loans(&held, at("2026-12-22T00:00:00Z"));

    assert_eq!(expired, [day("2026-11-01")]);
}
