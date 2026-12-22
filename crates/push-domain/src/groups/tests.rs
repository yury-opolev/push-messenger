//! When a group request takes the named users' locks, and when it does not.

use crate::error::DomainError;
use crate::ids::{ConversationId, UserId};
use crate::memory::stops::lock_probe;
use crate::testing::{TestService, befriend, service, user};

/// A person, a contact of theirs and a stranger to them.
async fn people() -> (TestService, UserId, UserId, UserId) {
    let (service, _) = service();
    let person = user(&service).await;
    let friend = user(&service).await;
    let stranger = user(&service).await;
    befriend(&service, person, friend).await;
    lock_probe::taken();
    (service, person, friend, stranger)
}

async fn group_of(service: &TestService, admin: UserId) -> ConversationId {
    let group = service.create_group(admin, "Team", &[]).await.unwrap();
    lock_probe::taken();
    group
}

#[tokio::test]
async fn a_refused_group_takes_no_lock() {
    let (service, person, friend, stranger) = people().await;
    let refused = service
        .create_group(person, "Team", &[friend, stranger])
        .await;
    assert_eq!(refused.err(), Some(DomainError::NotContact));
    assert!(lock_probe::taken().is_empty());
}

#[tokio::test]
async fn a_refused_addition_takes_no_lock() {
    let (service, person, friend, stranger) = people().await;
    let group = group_of(&service, person).await;
    let refused = service
        .add_members(person, group, &[friend, stranger])
        .await;
    assert_eq!(refused.err(), Some(DomainError::NotContact));
    assert!(lock_probe::taken().is_empty());
}

#[tokio::test]
async fn a_stop_before_the_lock_of_a_new_group_is_seen() {
    let (service, person, friend, _) = people().await;
    lock_probe::stop_at_next_lock(friend, person);
    let refused = service.create_group(person, "Team", &[friend]).await;
    assert_eq!(refused.err(), Some(DomainError::NotContact));
    assert_eq!(lock_probe::taken().len(), 1);
}

#[tokio::test]
async fn a_stop_before_the_lock_of_an_addition_is_seen() {
    let (service, person, friend, _) = people().await;
    let group = group_of(&service, person).await;
    lock_probe::stop_at_next_lock(friend, person);
    let refused = service.add_members(person, group, &[friend]).await;
    assert_eq!(refused.err(), Some(DomainError::NotContact));
    assert_eq!(lock_probe::taken().len(), 1);
}
