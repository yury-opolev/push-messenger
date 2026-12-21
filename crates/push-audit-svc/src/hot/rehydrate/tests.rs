use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn fact(text: &str, finalized: bool, held: bool, archive_bytes: u64) -> DayFact {
    DayFact {
        day: day(text),
        finalized,
        held,
        archive_bytes,
    }
}

#[test]
fn a_finalized_day_that_is_not_held_is_loaded() {
    let facts = [
        fact("2026-12-01", true, false, 10),
        fact("2026-12-02", true, true, 10),
        fact("2026-12-03", false, false, 10),
    ];

    let plan = plan_load(&facts, 0, u64::MAX).unwrap();

    assert_eq!(plan.load, [day("2026-12-01")]);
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
fn the_estimate_counts_the_days_to_load_and_the_loans_that_are_held() {
    let facts = [
        fact("2026-12-01", true, false, 10),
        fact("2026-12-02", true, false, 10),
        fact("2026-12-03", true, true, 1000),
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
