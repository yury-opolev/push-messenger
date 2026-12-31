//! The life of a connected computer: the list, its name, and how it ends.

use super::*;
use crate::computers::life::{ComputerInfo, ComputerState};

/// A world with a person and one connected computer.
pub(super) struct Desk {
    pub(super) world: World,
    pub(super) auth: Auth,
    pub(super) owner: Caller,
    pub(super) key: TestKey,
    pub(super) computer: Uuid,
}

pub(super) async fn desk() -> Desk {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    let computer = connect(&auth, &key, &code).await.unwrap();
    Desk {
        world,
        auth,
        owner,
        key,
        computer,
    }
}

impl Desk {
    pub(super) async fn listed(&self) -> Vec<ComputerInfo> {
        self.auth.computers_of(self.owner).await.unwrap()
    }

    async fn state(&self) -> ComputerState {
        self.listed().await.remove(0).state
    }

    pub(super) async fn reconnect(&self) -> Uuid {
        let code = grant(&self.auth, self.owner, &self.key).await;
        connect(&self.auth, &self.key, &code).await.unwrap()
    }

    pub(super) async fn leave_unused(&self, days: i32) {
        sqlx::query("UPDATE auth.computer SET last_used_at = now() - make_interval(days => $1)")
            .bind(days)
            .execute(&self.world.pool)
            .await
            .unwrap();
    }

    pub(super) async fn stay_away(&self, days: i32) {
        sqlx::query(
            "UPDATE auth.user_account SET signed_in_at = now() - make_interval(days => $1)",
        )
        .bind(days)
        .execute(&self.world.pool)
        .await
        .unwrap();
    }

    pub(super) async fn disconnect_itself(&self) -> Result<Uuid, AuthError> {
        self.auth
            .disconnect_by_key(&note(&self.key, "disconnect"))
            .await
    }
}

#[tokio::test]
async fn the_owner_sees_and_renames_only_their_own_computers() {
    let desk = desk().await;
    let other = person(&desk.world, &desk.auth, "other").await;
    let listed = desk.listed().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].computer_id, desk.computer);
    assert_eq!(listed[0].name, "Desk");
    assert_eq!(listed[0].key_thumbprint, desk.key.thumbprint());
    assert_eq!(listed[0].state, ComputerState::Connected);
    assert!(desk.auth.computers_of(other).await.unwrap().is_empty());

    desk.auth
        .rename_computer(desk.owner, desk.computer, "Attic")
        .await
        .unwrap();
    assert_eq!(desk.listed().await[0].name, "Attic");
    let refused = desk
        .auth
        .rename_computer(other, desk.computer, "Mine")
        .await;
    assert_eq!(refused, Err(AuthError::NotFound));
    let refused = desk.auth.disconnect_computer(other, desk.computer).await;
    assert_eq!(refused, Err(AuthError::NotFound));
    let refused = desk
        .auth
        .rename_computer(desk.owner, desk.computer, "")
        .await;
    assert!(matches!(refused, Err(AuthError::Invalid(_))));
}

#[tokio::test]
async fn a_disconnected_computer_is_gone_until_its_owner_connects_it_again() {
    let desk = desk().await;
    desk.auth
        .disconnect_computer(desk.owner, desk.computer)
        .await
        .unwrap();
    assert!(desk.listed().await.is_empty());
    assert_eq!(
        desk.disconnect_itself().await,
        Err(AuthError::ComputerDisconnected)
    );
    let again = desk
        .auth
        .disconnect_computer(desk.owner, desk.computer)
        .await;
    assert_eq!(again, Err(AuthError::NotFound));

    assert_eq!(desk.reconnect().await, desk.computer);
    assert_eq!(desk.state().await, ComputerState::Connected);
}

#[tokio::test]
async fn a_freed_key_may_go_to_another_person_as_a_new_computer() {
    let desk = desk().await;
    desk.auth
        .see_computer(desk.owner, desk.computer)
        .await
        .unwrap();
    desk.disconnect_itself().await.unwrap();
    let other = person(&desk.world, &desk.auth, "other").await;
    let code = grant(&desk.auth, other, &desk.key).await;
    let theirs = connect(&desk.auth, &desk.key, &code).await.unwrap();
    assert_ne!(theirs, desk.computer);
    assert!(desk.listed().await.is_empty());
}

#[tokio::test]
async fn an_unknown_key_is_not_connected() {
    let desk = desk().await;
    let stranger = TestKey::generate();
    let refused = desk
        .auth
        .disconnect_by_key(&note(&stranger, "disconnect"))
        .await;
    assert_eq!(refused, Err(AuthError::ComputerNotConnected));
    let refused = desk
        .auth
        .disconnect_by_key(&note(&desk.key, "connect"))
        .await;
    assert_eq!(refused, Err(AuthError::TokenInvalid));
}

#[tokio::test]
async fn ninety_days_without_use_end_a_computer() {
    let desk = desk().await;
    desk.leave_unused(89).await;
    assert_eq!(desk.auth.end_unused_computers().await, Ok(0));
    assert_eq!(desk.state().await, ComputerState::Connected);

    desk.leave_unused(90).await;
    // It is over at once, not only when the sweep comes by.
    assert_eq!(desk.state().await, ComputerState::Expired);
    assert_eq!(
        desk.disconnect_itself().await,
        Err(AuthError::ComputerExpired)
    );
    assert_eq!(desk.auth.end_unused_computers().await, Ok(1));
    assert_eq!(desk.auth.end_unused_computers().await, Ok(0));
    assert_eq!(desk.state().await, ComputerState::Expired);
    assert_eq!(
        desk.disconnect_itself().await,
        Err(AuthError::ComputerExpired)
    );

    assert_eq!(desk.reconnect().await, desk.computer);
    assert_eq!(desk.state().await, ComputerState::Connected);
}

#[tokio::test]
async fn an_owner_who_stays_away_must_sign_in_and_that_is_enough() {
    let desk = desk().await;
    desk.stay_away(29).await;
    assert_eq!(desk.state().await, ComputerState::Connected);
    desk.stay_away(30).await;
    assert_eq!(desk.state().await, ComputerState::OwnerSignInNeeded);

    // Another computer cannot take the key meanwhile, and a sweep ends nothing.
    assert_eq!(desk.auth.end_unused_computers().await, Ok(0));
    let device = desk.owner.device_id;
    desk.auth
        .login_device("owner@example.com", "correct horse", device)
        .await
        .unwrap();
    assert_eq!(desk.state().await, ComputerState::Connected);
}

#[tokio::test]
async fn a_refresh_is_no_sign_in() {
    let (world, auth) = computer_world().await;
    let tokens = password_user(&auth, &world.pool, "owner", 1)
        .await
        .remove(0);
    let owner = caller(&tokens);
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    let computer = connect(&auth, &key, &code).await.unwrap();
    let desk = Desk {
        world,
        auth,
        owner,
        key,
        computer,
    };
    desk.stay_away(30).await;
    desk.auth.refresh(&tokens.refresh_token).await.unwrap();
    assert_eq!(desk.state().await, ComputerState::OwnerSignInNeeded);
}

#[tokio::test]
async fn the_owner_rule_can_be_off() {
    let mut desk = desk().await;
    let settings = ComputerSettings {
        owner_sign_in_days: 0,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    desk.auth = desk.auth.clone().with_computers(Some(settings));
    desk.stay_away(3000).await;
    assert_eq!(desk.state().await, ComputerState::Connected);
}
