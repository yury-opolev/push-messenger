use push_audit::record::RecordVersion;

use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

const GENESIS: Hash = Hash([9; 32]);

/// A manifest of `text` that links to `previous`. `records` tells two manifests of a day apart.
fn candidate(text: &str, generation: i64, previous: Hash, records: u64) -> Candidate {
    Candidate::new(
        generation,
        Manifest {
            v: RecordVersion,
            day: day(text),
            shard: 0,
            previous,
            objects: Vec::new(),
            records,
            first_hash: None,
            last_hash: None,
        },
    )
}

/// Three days that form one chain from the genesis, written by generation 1.
fn chain() -> Vec<Candidate> {
    let first = candidate("2026-12-01", 1, GENESIS, 1);
    let second = candidate("2026-12-02", 1, first.hash, 2);
    let third = candidate("2026-12-03", 1, second.hash, 3);
    vec![first, second, third]
}

fn days(plan: &Plan) -> Vec<String> {
    plan.days.iter().map(|day| day.day.to_string()).collect()
}

fn empty() -> Tail {
    Tail {
        chain_start: None,
        latest: None,
    }
}

fn no_markers() -> BTreeMap<Day, Committed> {
    BTreeMap::new()
}

#[test]
fn an_empty_ledger_gets_the_chain_start_and_every_day() {
    let found = chain();

    let plan = plan(&found, &no_markers(), &empty(), 0).unwrap();

    assert_eq!(days(&plan), ["2026-12-01", "2026-12-02", "2026-12-03"]);
    let start = plan.start.unwrap();
    assert_eq!((start.day, start.genesis), (day("2026-12-01"), GENESIS));
    assert_eq!(plan.days[1].manifest, found[1].hash);
    assert_eq!(plan.days[1].generation, 1);
}

#[test]
fn a_ledger_that_is_behind_gets_only_the_days_after_its_latest() {
    let found = chain();
    let tail = Tail {
        chain_start: Some(ChainStart {
            shard: 0,
            day: day("2026-12-01"),
            genesis: GENESIS,
        }),
        latest: Some((day("2026-12-01"), found[0].hash)),
    };

    let plan = plan(&found, &no_markers(), &tail, 0).unwrap();

    assert_eq!(days(&plan), ["2026-12-02", "2026-12-03"]);
    assert!(plan.start.is_none());
}

#[test]
fn a_ledger_that_is_whole_needs_nothing() {
    let found = chain();
    let tail = Tail {
        chain_start: None,
        latest: Some((day("2026-12-03"), found[2].hash)),
    };

    let plan = plan(&found, &no_markers(), &tail, 0).unwrap();

    assert!(plan.days.is_empty() && plan.start.is_none());
}

#[test]
fn the_marker_picks_among_the_manifests_of_a_day() {
    let mut found = chain();
    let rival = candidate("2026-12-02", 2, found[0].hash, 99);
    let markers = BTreeMap::from([(
        day("2026-12-02"),
        Committed {
            manifest: rival.hash,
            generation: 2,
        },
    )]);
    found.push(rival.clone());
    found[2] = candidate("2026-12-03", 2, rival.hash, 3);

    let plan = plan(&found, &markers, &empty(), 0).unwrap();

    assert_eq!(plan.days[1].manifest, rival.hash);
    assert_eq!(plan.days[1].generation, 2);
    assert_eq!(days(&plan).len(), 3);
}

#[test]
fn without_a_marker_the_one_manifest_that_links_is_taken() {
    let mut found = chain();
    found.push(candidate("2026-12-02", 2, Hash([5; 32]), 99));

    let plan = plan(&found, &no_markers(), &empty(), 0).unwrap();

    assert_eq!(plan.days[1].manifest, found[1].hash);
}

#[test]
fn two_manifests_that_link_and_no_marker_are_ambiguous() {
    let mut found = chain();
    found.push(candidate("2026-12-02", 2, found[0].hash, 99));

    let refused = plan(&found, &no_markers(), &empty(), 0).unwrap_err();

    assert_eq!(
        refused,
        RebuildError::Ambiguous {
            day: day("2026-12-02"),
            generations: vec![1, 2]
        }
    );
}

#[test]
fn a_marker_without_its_manifest_is_refused() {
    let markers = BTreeMap::from([(
        day("2026-12-02"),
        Committed {
            manifest: Hash([7; 32]),
            generation: 1,
        },
    )]);

    let refused = plan(&chain(), &markers, &empty(), 0).unwrap_err();

    assert_eq!(refused, RebuildError::MarkerMismatch(day("2026-12-02")));
}

#[test]
fn a_day_that_does_not_link_to_the_one_before_is_refused() {
    let mut found = chain();
    found[2] = candidate("2026-12-03", 1, Hash([1; 32]), 3);

    let refused = plan(&found, &no_markers(), &empty(), 0).unwrap_err();

    assert_eq!(refused, RebuildError::BrokenLink(day("2026-12-03")));
}

#[test]
fn the_first_day_must_link_to_the_ledgers_latest_manifest() {
    let found = chain();
    let tail = Tail {
        chain_start: None,
        latest: Some((day("2026-12-01"), Hash([3; 32]))),
    };

    let refused = plan(&found, &no_markers(), &tail, 0).unwrap_err();

    assert_eq!(refused, RebuildError::BrokenLink(day("2026-12-02")));
}

#[test]
fn a_missing_day_between_two_manifests_is_a_gap() {
    let mut found = chain();
    found.remove(1);

    let refused = plan(&found, &no_markers(), &empty(), 0).unwrap_err();

    assert_eq!(refused, RebuildError::Gap(day("2026-12-02")));
}

#[test]
fn an_empty_archive_has_nothing_to_rebuild() {
    let plan = plan(&[], &no_markers(), &empty(), 0).unwrap();

    assert!(plan.days.is_empty() && plan.start.is_none());
}

#[test]
fn the_first_days_the_archive_may_have_deleted_are_skipped_without_a_new_chain_start() {
    let found = chain();
    let only_last = &found[2..];
    let expired = BTreeSet::from([day("2026-12-01"), day("2026-12-02")]);
    let tail = Tail {
        chain_start: Some(ChainStart {
            shard: 0,
            day: day("2026-12-01"),
            genesis: GENESIS,
        }),
        latest: None,
    };

    let plan = plan_expired(only_last, &no_markers(), &tail, 0, &expired).unwrap();
    let fresh = plan_expired(only_last, &no_markers(), &empty(), 0, &expired).unwrap();

    assert_eq!(days(&plan), ["2026-12-03"]);
    assert!(plan.start.is_none());
    assert_eq!(days(&fresh), ["2026-12-03"]);
    assert_eq!(fresh.start.unwrap().day, day("2026-12-03"));
}

#[test]
fn a_missing_day_that_is_not_expired_or_comes_after_a_chosen_day_is_still_a_gap() {
    let found = chain();
    let tail = Tail {
        chain_start: Some(ChainStart {
            shard: 0,
            day: day("2026-12-01"),
            genesis: GENESIS,
        }),
        latest: None,
    };
    let middle = BTreeSet::from([day("2026-12-02")]);
    let without_second = [found[0].clone(), found[2].clone()];

    let not_marked = plan_expired(&found[2..], &no_markers(), &tail, 0, &BTreeSet::new());
    let in_the_middle = plan_expired(&without_second, &no_markers(), &tail, 0, &middle);

    assert_eq!(
        not_marked.unwrap_err(),
        RebuildError::Gap(day("2026-12-01"))
    );
    assert_eq!(
        in_the_middle.unwrap_err(),
        RebuildError::Gap(day("2026-12-02"))
    );
}
