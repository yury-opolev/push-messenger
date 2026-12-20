//! Verifying a range of days: completeness needs the expected range and a trusted anchor.

use push_audit::{ArchiveDay, ArchiveObject, Assurance, ExpectedRange, Hash, Problem, verify_days};

use crate::chain::archive;

/// Three linked days, 2026-12-20 to 2026-12-22, with 4, 0 and 4 records.
fn three_days() -> Vec<ArchiveDay> {
    let first = archive("2026-12-20", Hash::ZERO, 4);
    let empty = archive("2026-12-21", first.manifest.hash(), 0);
    let third = archive("2026-12-22", empty.manifest.hash(), 4);
    vec![first, empty, third]
}

fn range(anchor: Option<Hash>) -> ExpectedRange {
    ExpectedRange {
        shard: 0,
        from_day: "2026-12-20".parse().unwrap(),
        to_day: "2026-12-22".parse().unwrap(),
        genesis: Hash::ZERO,
        anchor,
    }
}

#[test]
fn a_range_that_matches_its_anchor_is_complete() {
    let days = three_days();
    let anchor = days[2].manifest.hash();

    let verification = verify_days(&range(Some(anchor)), &days);

    assert_eq!(verification.problems, Vec::new());
    assert_eq!(verification.records, 8);
    assert_eq!(verification.next_genesis, anchor);
    assert_eq!(verification.assurance, Assurance::Complete);
}

#[test]
fn a_range_without_an_anchor_is_only_consistent() {
    let verification = verify_days(&range(None), &three_days());

    assert_eq!(verification.problems, Vec::new());
    assert_eq!(verification.assurance, Assurance::ConsistentOnly);
}

#[test]
fn dropped_trailing_days_are_found() {
    let mut days = three_days();
    days.truncate(1);

    let verification = verify_days(&range(None), &days);

    assert_eq!(
        verification.problems,
        vec![Problem::MissingDays {
            from: "2026-12-21".parse().unwrap(),
            to: "2026-12-22".parse().unwrap(),
        }]
    );
    assert_eq!(verification.assurance, Assurance::Failed);
}

#[test]
fn an_empty_archive_for_a_range_is_found() {
    let verification = verify_days(&range(None), &[]);

    assert_eq!(
        verification.problems,
        vec![Problem::MissingDays {
            from: "2026-12-20".parse().unwrap(),
            to: "2026-12-22".parse().unwrap(),
        }]
    );
    assert_eq!(verification.records, 0);
    assert_eq!(verification.assurance, Assurance::Failed);
}

#[test]
fn a_missing_day_in_the_middle_is_found() {
    let mut days = three_days();
    days.remove(1);

    let found = verify_days(&range(None), &days).problems;

    assert_eq!(
        found[0],
        Problem::MissingDays {
            from: "2026-12-21".parse().unwrap(),
            to: "2026-12-21".parse().unwrap(),
        }
    );
}

#[test]
fn a_changed_manifest_breaks_the_link_from_the_next_day() {
    let mut days = three_days();
    days[0].manifest.records = 3;

    let found = verify_days(&range(None), &days).problems;

    assert_eq!(
        found,
        vec![
            Problem::RecordCount {
                listed: 3,
                found: 4
            },
            Problem::ManifestLink {
                day: "2026-12-21".parse().unwrap(),
                expected: days[0].manifest.hash(),
            },
        ]
    );
}

/// The last day with its records and manifest rebuilt by someone who knows the format.
fn rebuilt_suffix() -> Vec<ArchiveDay> {
    let mut days = three_days();
    days[2] = archive("2026-12-22", days[1].manifest.hash(), 3);
    days
}

#[test]
fn a_rebuilt_suffix_passes_without_an_anchor() {
    let verification = verify_days(&range(None), &rebuilt_suffix());

    assert_eq!(verification.problems, Vec::new());
    assert_eq!(verification.assurance, Assurance::ConsistentOnly);
}

#[test]
fn a_rebuilt_suffix_is_found_by_the_anchor() {
    let anchor = three_days()[2].manifest.hash();

    let verification = verify_days(&range(Some(anchor)), &rebuilt_suffix());

    assert_eq!(
        verification.problems,
        vec![Problem::AnchorMismatch { expected: anchor }]
    );
    assert_eq!(verification.assurance, Assurance::Failed);
}

#[test]
fn a_manifest_of_another_shard_is_found() {
    let mut days = three_days();
    days[0].manifest.shard = 7;

    let found = verify_days(&range(None), &days).problems;

    assert!(
        found.contains(&Problem::WrongShard {
            day: "2026-12-20".parse().unwrap(),
            shard: 7
        }),
        "{found:?}"
    );
}

#[test]
fn a_repeated_or_outside_day_is_found() {
    let mut days = three_days();
    days.insert(1, days[0].clone());
    days.push(archive("2026-12-23", days[3].manifest.hash(), 1));

    let found = verify_days(&range(None), &days).problems;

    assert_eq!(
        found,
        vec![
            Problem::UnexpectedDay {
                day: "2026-12-20".parse().unwrap()
            },
            Problem::UnexpectedDay {
                day: "2026-12-23".parse().unwrap()
            },
        ]
    );
}

#[test]
fn a_reversed_range_is_refused() {
    let reversed = ExpectedRange {
        from_day: "2026-12-22".parse().unwrap(),
        to_day: "2026-12-20".parse().unwrap(),
        ..range(None)
    };

    let verification = verify_days(&reversed, &three_days());

    assert_eq!(
        verification.problems,
        vec![Problem::ReversedRange {
            from: "2026-12-22".parse().unwrap(),
            to: "2026-12-20".parse().unwrap(),
        }]
    );
    assert_eq!(verification.assurance, Assurance::Failed);
}

#[test]
fn duplicate_object_names_are_found() {
    let mut day = archive("2026-12-20", Hash::ZERO, 4);
    let listed = day.manifest.objects[0].clone();
    day.manifest.objects.push(listed);
    day.objects.push(ArchiveObject {
        name: "part-1".to_string(),
        text: String::new(),
    });

    let found = verify_days(&range(None), &[day]).problems;

    assert!(
        found.contains(&Problem::DuplicateListed {
            name: "part-0".to_string()
        }),
        "{found:?}"
    );
    assert!(
        found.contains(&Problem::DuplicateObject {
            name: "part-1".to_string()
        }),
        "{found:?}"
    );
}
