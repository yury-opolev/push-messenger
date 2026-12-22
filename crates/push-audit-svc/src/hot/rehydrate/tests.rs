use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn fact(text: &str, finalized: bool, held: Held, archive_bytes: u64) -> DayFact {
    DayFact {
        day: day(text),
        finalized,
        held,
        window: false,
        archive_bytes,
    }
}

fn planned(text: &str, loan: bool) -> Planned {
    Planned {
        day: day(text),
        loan,
    }
}

#[test]
fn a_day_is_loaded_extended_or_left_as_it_is_by_what_the_hot_store_holds() {
    let facts = [
        fact("2026-12-01", true, Held::No, 10),
        fact("2026-12-02", true, Held::Window, 10),
        fact("2026-12-03", false, Held::No, 10),
        fact("2026-12-04", true, Held::Loan, 10),
    ];

    let plan = plan_load(&facts, 0, u64::MAX).unwrap();

    assert_eq!(plan.load, [planned("2026-12-01", true)]);
    assert_eq!(plan.extend, [day("2026-12-04")]);
    assert_eq!(
        plan.skipped,
        [
            Skipped {
                day: day("2026-12-02"),
                reason: SkipReason::AlreadyLoaded
            },
            Skipped {
                day: day("2026-12-03"),
                reason: SkipReason::NotFinalized
            },
        ]
    );
}

#[test]
fn a_day_in_the_keepers_window_is_no_loan_and_does_not_count_against_the_cap() {
    let inside = DayFact {
        window: true,
        ..fact("2026-12-20", true, Held::No, 1000)
    };

    let plan = plan_load(&[inside], 0, 0).unwrap();

    assert_eq!(plan.load, [planned("2026-12-20", false)]);
}

#[test]
fn the_estimate_counts_the_days_to_load_and_the_loans_that_are_held() {
    let facts = [
        fact("2026-12-01", true, Held::No, 10),
        fact("2026-12-02", true, Held::No, 10),
        fact("2026-12-03", true, Held::Loan, 1000),
    ];
    let needed = 2 * 10 * HOT_BYTES_PER_ARCHIVE_BYTE + 5;

    let refused = plan_load(&facts, 5, needed - 1);
    let allowed = plan_load(&facts, 5, needed);

    assert_eq!(
        refused,
        Err(TooLarge {
            needed,
            cap: needed - 1
        })
    );
    assert!(allowed.is_ok());
}
