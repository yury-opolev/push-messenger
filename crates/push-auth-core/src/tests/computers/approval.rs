//! A computer that a typed code brought waits for its owner.

use super::life::{Desk, desk};
use super::*;
use crate::computers::approval::Connection;
use crate::computers::life::{ComputerInfo, ComputerState};

const SID: &str = "0123456789abcdef";

/// A person, and a computer that waits for the approval.
struct Waiting {
    world: World,
    auth: Auth,
    owner: Caller,
    key: TestKey,
    computer: Uuid,
}

async fn waiting() -> Waiting {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = auth.computer_enrollment_code(owner).await.unwrap().code;
    let used = type_code(&auth, &key, &code, "Attic").await;
    assert_eq!(used, AuthError::ApprovalNeeded);
    let computer = auth.computers_of(owner).await.unwrap()[0].computer_id;
    Waiting {
        world,
        auth,
        owner,
        key,
        computer,
    }
}

async fn connection(auth: &Auth, key: &TestKey) -> Connection {
    auth.connection_of(&note(key, "status")).await.unwrap()
}

async fn open(auth: &Auth, key: &TestKey) -> Result<(), AuthError> {
    let token = session_note(key, SID);
    auth.open_session(&token, "Fix").await.map(|_| ())
}

impl Waiting {
    async fn approve(&self) -> Result<(), AuthError> {
        let key = self.key.thumbprint();
        self.auth
            .approve_computer(self.owner, self.computer, &key)
            .await
    }

    async fn age(&self, seconds: i32) {
        age_waits(&self.world, seconds).await;
    }

    async fn listed(&self) -> Vec<ComputerInfo> {
        self.auth.computers_of(self.owner).await.unwrap()
    }

    /// It is over for everybody, and stays so.
    async fn assert_over(&self) {
        assert_eq!(connection(&self.auth, &self.key).await, Connection::Over);
        assert!(self.approve().await.is_err());
        assert_eq!(
            open(&self.auth, &self.key).await,
            Err(AuthError::ComputerNotConnected)
        );
    }
}

async fn age_waits(world: &World, seconds: i32) {
    sqlx::query(
        "UPDATE auth.computer SET waiting_until = waiting_until - make_interval(secs => $1)",
    )
    .bind(f64::from(seconds))
    .execute(&world.pool)
    .await
    .unwrap();
}

async fn reset_password(world: &World, auth: &Auth) {
    auth.forgot_password("owner@example.com").await.unwrap();
    let link: String = sqlx::query_scalar(
        "SELECT payload->'params'->>'link' FROM auth.outbox WHERE kind = 'email.send' \
         AND payload->>'template' = 'reset_password'",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let token = link.split_once("?token=").unwrap().1;
    auth.reset_password(token, "battery staple").await.unwrap();
}

#[tokio::test]
async fn a_waiting_computer_opens_no_session_until_it_is_approved() {
    let waiting = waiting().await;
    let (auth, key) = (&waiting.auth, &waiting.key);
    assert_eq!(connection(auth, key).await, Connection::Waiting);
    assert_eq!(open(auth, key).await, Err(AuthError::ComputerNotConnected));
    let listed = waiting.listed().await.remove(0);
    assert_eq!(listed.state, ComputerState::ApprovalNeeded);
    assert_eq!(listed.key_thumbprint, key.thumbprint());
    assert_eq!((listed.name.as_str(), listed.is_new), ("Attic", false));
    assert_eq!(listed.approval.unwrap().name, "Attic");

    waiting.approve().await.unwrap();
    let connected = Connection::Connected(waiting.computer);
    assert_eq!(connection(auth, key).await, connected);
    assert_eq!(open(auth, key).await, Ok(()));
    let listed = waiting.listed().await.remove(0);
    assert_eq!(listed.state, ComputerState::Connected);
    assert_eq!(listed.connected_by.as_deref(), Some("code"));
    assert!(listed.is_new && listed.approval.is_none());
    assert_eq!(waiting.approve().await, Err(AuthError::NotFound));
}

#[tokio::test]
async fn declined_and_too_late_look_the_same_to_the_program() {
    let declined = waiting().await;
    let owner = declined.owner;
    declined
        .auth
        .disconnect_computer(owner, declined.computer)
        .await
        .unwrap();
    declined.assert_over().await;
    assert!(declined.listed().await.is_empty());

    let late = waiting().await;
    late.age(599).await;
    assert_eq!(connection(&late.auth, &late.key).await, Connection::Waiting);
    late.age(1).await;
    late.assert_over().await;
    assert!(late.listed().await.is_empty());
    let nobody = TestKey::generate();
    assert_eq!(connection(&late.auth, &nobody).await, Connection::Over);

    // The sweep removes what is left, and that changes no answer.
    for waiting in [declined, late] {
        waiting.auth.remove_unapproved().await.unwrap();
        waiting.assert_over().await;
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM auth.computer")
            .fetch_one(&waiting.world.pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}

#[tokio::test]
async fn only_the_owner_approves_and_only_the_key_that_they_saw() {
    let waiting = waiting().await;
    let other = person(&waiting.world, &waiting.auth, "other").await;
    let (auth, computer) = (&waiting.auth, waiting.computer);
    let key = waiting.key.thumbprint();
    let by_other = auth.approve_computer(other, computer, &key).await;
    assert_eq!(by_other, Err(AuthError::NotFound));
    let unseen = TestKey::generate().thumbprint();
    let other_key = auth
        .approve_computer(waiting.owner, computer, &unseen)
        .await;
    assert_eq!(other_key, Err(AuthError::NotFound));
    let declined = auth.disconnect_computer(other, computer).await;
    assert_eq!(declined, Err(AuthError::NotFound));
    let connection = connection(auth, &waiting.key).await;
    assert_eq!(connection, Connection::Waiting);
}

#[tokio::test]
async fn the_wait_ends_with_the_device_the_password_the_person_and_the_setting() {
    let revoked = waiting().await;
    let owner = revoked.owner;
    revoked
        .auth
        .revoke_device(owner, owner.device_id)
        .await
        .unwrap();
    revoked.assert_over().await;

    let reset = waiting().await;
    reset_password(&reset.world, &reset.auth).await;
    reset.assert_over().await;

    let disabled = waiting().await;
    sqlx::query("UPDATE auth.user_account SET disabled_at = now()")
        .execute(&disabled.world.pool)
        .await
        .unwrap();
    disabled.assert_over().await;

    let mut off = waiting().await;
    let settings = ComputerSettings {
        typed_codes: false,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    off.auth = off.auth.with_computers(Some(settings));
    off.assert_over().await;
    assert!(off.listed().await.is_empty());
}

impl Desk {
    async fn wait_as(&self, name: &str) {
        let code = self.auth.computer_enrollment_code(self.owner).await;
        let used = type_code(&self.auth, &self.key, &code.unwrap().code, name).await;
        assert_eq!(used, AuthError::ApprovalNeeded);
    }

    async fn approve(&self) -> Result<(), AuthError> {
        let key = self.key.thumbprint();
        self.auth
            .approve_computer(self.owner, self.computer, &key)
            .await
    }
}

#[tokio::test]
async fn a_connected_computer_stays_as_it_is_until_the_approval() {
    let desk = desk().await;
    desk.wait_as("Attic").await;
    let listed = desk.listed().await.remove(0);
    assert_eq!(listed.state, ComputerState::Connected);
    assert_eq!(listed.name, "Desk");
    assert_eq!(listed.approval.unwrap().name, "Attic");
    assert_eq!(open(&desk.auth, &desk.key).await, Ok(()));
    assert_eq!(connection(&desk.auth, &desk.key).await, Connection::Waiting);

    // Nobody approves: nothing has changed, and the program learns that, also after a sweep.
    age_waits(&desk.world, 600).await;
    assert_eq!(desk.approve().await, Err(AuthError::NotFound));
    for _ in 0..2 {
        assert_eq!(connection(&desk.auth, &desk.key).await, Connection::Over);
        desk.auth.remove_unapproved().await.unwrap();
    }
    assert_eq!(open(&desk.auth, &desk.key).await, Ok(()));
    assert_eq!(desk.listed().await[0].name, "Desk");
    // No program asks any more: the request is forgotten.
    age_waits(&desk.world, 3600).await;
    desk.auth.remove_unapproved().await.unwrap();
    let connected = Connection::Connected(desk.computer);
    assert_eq!(connection(&desk.auth, &desk.key).await, connected);

    desk.wait_as("Attic").await;
    desk.approve().await.unwrap();
    let listed = desk.listed().await.remove(0);
    assert_eq!((listed.name.as_str(), listed.approval), ("Attic", None));
    assert_eq!(connection(&desk.auth, &desk.key).await, connected);
}

#[tokio::test]
async fn a_password_reset_does_not_look_like_an_approval() {
    let desk = desk().await;
    desk.wait_as("Attic").await;
    reset_password(&desk.world, &desk.auth).await;
    assert_eq!(connection(&desk.auth, &desk.key).await, Connection::Over);
    assert_eq!(desk.approve().await, Err(AuthError::NotFound));
}

#[tokio::test]
async fn a_computer_that_ended_comes_back_only_with_the_approval() {
    let desk = desk().await;
    open(&desk.auth, &desk.key).await.unwrap();
    desk.auth
        .disconnect_computer(desk.owner, desk.computer)
        .await
        .unwrap();
    desk.wait_as("Attic").await;
    assert_eq!(desk.listed().await[0].state, ComputerState::ApprovalNeeded);
    let refused = open(&desk.auth, &desk.key).await;
    assert_eq!(refused, Err(AuthError::ComputerDisconnected));
    // To decline it leaves it as it was, and the next code asks again.
    desk.auth
        .disconnect_computer(desk.owner, desk.computer)
        .await
        .unwrap();
    assert_eq!(connection(&desk.auth, &desk.key).await, Connection::Over);
    assert!(desk.listed().await.is_empty());

    desk.wait_as("Attic").await;
    desk.approve().await.unwrap();
    assert_eq!(open(&desk.auth, &desk.key).await, Ok(()));
    assert_eq!(desk.listed().await[0].computer_id, desk.computer);
}

#[tokio::test]
async fn the_browser_needs_no_approval_and_ends_the_wait() {
    let waiting = waiting().await;
    let code = grant(&waiting.auth, waiting.owner, &waiting.key).await;
    let connected = connect(&waiting.auth, &waiting.key, &code).await;
    assert_eq!(connected, Ok(waiting.computer));
    assert_eq!(waiting.approve().await, Err(AuthError::NotFound));
    let listed = waiting.listed().await.remove(0);
    assert_eq!((listed.name.as_str(), listed.approval), ("Desk", None));
    assert_eq!(listed.connected_by.as_deref(), Some("browser"));
}

#[tokio::test]
async fn a_waiting_computer_has_a_place_and_a_key_of_another_person_cannot_wait() {
    let desk = desk().await;
    let other = person(&desk.world, &desk.auth, "other").await;
    let code = desk.auth.computer_enrollment_code(other).await.unwrap();
    let taken = type_code(&desk.auth, &desk.key, &code.code, "Mine").await;
    assert_eq!(taken, AuthError::IdentityInUse);

    let settings = ComputerSettings {
        per_person: 2,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    let auth = desk.auth.clone().with_computers(Some(settings));
    let mut answers = Vec::new();
    for _ in 0..2 {
        let code = auth.computer_enrollment_code(desk.owner).await.unwrap();
        let key = TestKey::generate();
        answers.push(type_code(&auth, &key, &code.code, "More").await);
    }
    let full = AuthError::TooManyComputers { limit: 2 };
    assert_eq!(answers, [AuthError::ApprovalNeeded, full]);
}

#[tokio::test]
async fn the_key_that_two_people_wait_for_goes_to_the_first_who_agrees() {
    for in_browser in [false, true] {
        let waiting = waiting().await;
        first_who_agrees(&waiting, in_browser).await;
    }
}

async fn first_who_agrees(waiting: &Waiting, in_browser: bool) {
    let (auth, key) = (&waiting.auth, &waiting.key);
    let other = person(&waiting.world, auth, "other").await;
    let code = auth.computer_enrollment_code(other).await.unwrap().code;
    type_code(auth, key, &code, "Theirs").await;
    let theirs = auth.computers_of(other).await.unwrap()[0].computer_id;
    if in_browser {
        let code = grant(auth, waiting.owner, key).await;
        connect(auth, key, &code).await.unwrap();
    } else {
        waiting.approve().await.unwrap();
    }
    let connected = Connection::Connected(waiting.computer);
    assert_eq!(connection(auth, key).await, connected);
    assert!(auth.computers_of(other).await.unwrap().is_empty());
    // Also not when the key is free again.
    auth.disconnect_computer(waiting.owner, waiting.computer)
        .await
        .unwrap();
    let late = auth
        .approve_computer(other, theirs, &key.thumbprint())
        .await;
    assert_eq!(late, Err(AuthError::NotFound));
}

#[tokio::test]
async fn the_security_log_has_the_approval_and_the_refusal() {
    use super::super::{capture_logs, security_events};

    capture_logs();
    let (approved, declined) = (waiting().await, waiting().await);
    approved.approve().await.unwrap();
    declined
        .auth
        .disconnect_computer(declined.owner, declined.computer)
        .await
        .unwrap();
    let events_of = |computer: Uuid| -> Vec<String> {
        let id = computer.to_string();
        security_events()
            .iter()
            .filter(|event| event["computer_id"] == id.as_str())
            .map(|event| event["event"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        events_of(approved.computer),
        [
            "auth.computer.approval_needed",
            "auth.computer.approved",
            "auth.computer.connected"
        ]
    );
    assert_eq!(
        events_of(declined.computer),
        ["auth.computer.approval_needed", "auth.computer.declined"]
    );
}
