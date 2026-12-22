use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn moment(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn policy(days: i64, deleted_account_days: i64, legal_hold: bool) -> Policy {
    Policy::new(&Retention {
        days: Some(days),
        deleted_account_days: Some(deleted_account_days),
        legal_hold,
    })
}

#[test]
fn a_live_subject_expires_the_retention_days_after_the_day() {
    let expires = expires_at(day("2026-01-10"), None, &policy(30, 10, false));

    assert_eq!(expires, Some(moment("2026-02-09T00:00:00Z")));
}

#[test]
fn a_deleted_subject_expires_after_the_deleted_account_days() {
    let deleted = Some(moment("2026-01-20T12:00:00Z"));

    let expires = expires_at(day("2026-01-10"), deleted, &policy(365, 30, false));

    assert_eq!(expires, Some(moment("2026-02-19T12:00:00Z")));
}

#[test]
fn a_long_deleted_account_period_is_capped_at_the_lock() {
    let deleted = Some(moment("2026-01-20T00:00:00Z"));

    let expires = expires_at(day("2026-01-10"), deleted, &policy(30, 400, false));

    assert_eq!(expires, Some(moment("2027-02-14T00:00:00Z")));
}

#[test]
fn a_legal_hold_suspends_every_expiry() {
    let deleted = Some(moment("2026-01-20T00:00:00Z"));

    assert_eq!(
        expires_at(day("2026-01-10"), None, &policy(30, 30, true)),
        None
    );
    assert_eq!(
        expires_at(day("2026-01-10"), deleted, &policy(30, 30, true)),
        None
    );
}

#[test]
fn missing_retention_days_mean_no_expiry() {
    let policy = Policy::new(&Retention::default());

    let expires = expires_at(day("2026-01-10"), None, &policy).unwrap();

    assert!(expires > moment("3000-01-01T00:00:00Z"));
}

#[test]
fn the_horizon_of_a_live_subject_trails_now_by_the_retention_days() {
    let now = moment("2026-12-21T10:00:00Z");

    let found = horizon(None, &policy(30, 10, false), now).unwrap();

    assert_eq!(
        found,
        Horizon {
            day: day("2026-11-21"),
            all: false
        }
    );
}

#[test]
fn the_horizon_of_a_deleted_subject_covers_everything_once_its_period_is_over() {
    let now = moment("2026-12-21T10:00:00Z");
    let policy = policy(365, 10, false);

    let over = horizon(Some(moment("2026-12-01T00:00:00Z")), &policy, now).unwrap();
    let running = horizon(Some(moment("2026-12-20T00:00:00Z")), &policy, now).unwrap();

    assert_eq!(
        over,
        Horizon {
            day: day("2026-12-21"),
            all: true
        }
    );
    assert_eq!(
        running,
        Horizon {
            day: day("2025-12-21"),
            all: false
        }
    );
}

#[test]
fn a_legal_hold_and_a_period_without_end_give_no_horizon() {
    let now = moment("2026-12-21T10:00:00Z");

    assert_eq!(horizon(None, &policy(30, 30, true), now), None);
    assert_eq!(
        horizon(None, &Policy::new(&Retention::default()), now),
        None
    );
}
