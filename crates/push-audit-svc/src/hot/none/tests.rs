use push_audit::record::Timestamp;

use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

#[tokio::test]
async fn writes_are_accepted_and_nothing_is_held() {
    let today = day("2026-12-21");

    NoHot.insert(&[]).await.unwrap();
    NoHot.ensure_days(today, today).await.unwrap();

    assert!(NoHot.days().await.unwrap().is_empty());
    assert_eq!(NoHot.family_sizes().await.unwrap().iter().count(), 0);
}

#[tokio::test]
async fn the_store_that_is_off_cannot_be_read() {
    let today = day("2026-12-21");
    let query = Query {
        from: today,
        to: today,
        conversation: None,
        actor: None,
    };

    assert!(matches!(
        NoHot.candidates(&query).await,
        Err(HotError::Disabled)
    ));
    assert!(matches!(
        NoHot.day_lines(today, 0).await,
        Err(HotError::Disabled)
    ));
    assert!(matches!(
        NoHot.loaded_days(today, today).await,
        Err(HotError::Disabled)
    ));
}

#[tokio::test]
async fn every_day_locks_and_no_loan_or_subject_changes() {
    let today = day("2026-12-21");
    let until = Timestamp("2026-12-22T00:00:00Z".parse().unwrap());

    assert!(NoHot.try_lock_day(today).await.unwrap().is_some());
    NoHot.reset_day(today).await.unwrap();
    NoHot.drop_day(today).await.unwrap();
    assert_eq!(NoHot.extend_loan(today, until).await.unwrap(), None);
    assert!(!NoHot.drop_expired_loan(today).await.unwrap());
    assert_eq!(NoHot.expire_subject(Uuid::nil(), today).await.unwrap(), 0);
}
