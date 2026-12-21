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
