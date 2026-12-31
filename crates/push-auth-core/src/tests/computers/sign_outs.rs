//! What signs a person out everywhere ends every connected computer of the person.

use serde_json::Value;

use super::super::agent_key::{enrolled, key_world};
use super::super::agents::wait_for_account_waiters;
use super::super::{capture_logs, reset_password, security_events};
use super::life::{Desk, desk};
use super::names::connection;
use super::*;
use crate::computers::approval::Connection;
use crate::computers::life::ComputerState;

const SID: &str = "0123456789abcdef";

/// What signs a person out everywhere.
#[derive(Debug, Clone, Copy)]
enum SignOut {
    PasswordReset,
    Operator,
    /// The person is disabled and enabled again.
    Disable,
    /// The same, where a replica of the previous version disabled the person.
    DisableBefore,
}

const EVERY: [SignOut; 4] = [
    SignOut::PasswordReset,
    SignOut::Operator,
    SignOut::Disable,
    SignOut::DisableBefore,
];

impl SignOut {
    async fn run(self, world: &World, auth: &Auth, owner: Uuid) {
        match self {
            Self::PasswordReset => reset_password(auth, &world.pool, "owner").await,
            Self::Operator => {
                auth.revoke_user_sessions(owner).await.unwrap();
            }
            Self::Disable => {
                auth.disable_person(owner).await.unwrap();
                auth.enable_person(owner).await.unwrap();
            }
            Self::DisableBefore => {
                disable_as_before(world, owner).await;
                auth.enable_person(owner).await.unwrap();
            }
        }
    }

    fn ended_by(self) -> &'static str {
        match self {
            Self::PasswordReset => "owner",
            Self::Operator | Self::Disable | Self::DisableBefore => "operator",
        }
    }
}

/// Disables the person and revokes the devices, and leaves the computers alone.
async fn disable_as_before(world: &World, owner: Uuid) {
    for change in [
        "UPDATE auth.user_account SET disabled_at = now() WHERE user_id = $1",
        "UPDATE auth.device SET revoked_at = now() WHERE user_id = $1",
        "UPDATE auth.refresh_token SET revoked_at = now() WHERE device_id IN \
         (SELECT device_id FROM auth.device WHERE user_id = $1)",
    ] {
        let change = sqlx::query(change).bind(owner).execute(&world.pool);
        change.await.unwrap();
    }
}

impl Desk {
    async fn sign_out(&self, by: SignOut) {
        by.run(&self.world, &self.auth, self.owner.user_id).await;
    }

    async fn sign_in_again(&self) -> Caller {
        let password = match self.auth.login("owner@example.com", "battery staple").await {
            Ok(registration) => registration,
            Err(_) => self
                .auth
                .login("owner@example.com", "correct horse")
                .await
                .unwrap(),
        };
        let device = self
            .auth
            .register_device(&password.token, Uuid::now_v7(), "Phone", "ios");
        caller(&device.await.unwrap())
    }
}

#[tokio::test]
async fn every_computer_of_the_person_ends_with_its_sessions_and_events() {
    for by in EVERY {
        let mut desk = desk().await;
        let second_key = TestKey::generate();
        let code = grant(&desk.auth, desk.owner, &second_key).await;
        let second = connect(&desk.auth, &second_key, &code).await.unwrap();
        let session = desk.open(SID).await.unwrap();
        let tokens = desk.sign_in(&session).await.unwrap();
        let late = desk.open(SID).await.unwrap();
        for kind in ["computer.changed", "computers.changed"] {
            desk.taken(kind).await;
        }

        desk.sign_out(by).await;

        let refused = desk.open(SID).await.map(|_| ());
        assert_eq!(refused, Err(AuthError::ComputerDisconnected), "{by:?}");
        let refused = desk.auth.refresh(&tokens.refresh_token).await;
        assert_eq!(refused, Err(AuthError::Unauthorized), "{by:?}");
        let refused = desk.sign_in(&late).await;
        assert_eq!(refused, Err(AuthError::Unauthorized), "{by:?}");
        let revoked = desk.taken("device.revoked").await;
        let session_device = json!(tokens.device_id);
        assert!(
            revoked
                .iter()
                .any(|event| event["device_id"] == session_device)
        );

        let mut ended = desk.taken("computer.changed").await;
        ended.sort_by_key(|event| event["computer_id"].as_str().unwrap().to_owned());
        let computers: Vec<_> = ended.iter().map(|event| &event["computer_id"]).collect();
        assert_eq!(computers, [&json!(desk.computer), &json!(second)], "{by:?}");
        for event in &ended {
            assert_eq!(event["change"], "ended");
            assert_eq!(event["ended_by"], by.ended_by());
        }
        assert!(!desk.taken("computers.changed").await.is_empty());

        // Only a new token registers a device, also when the computer is connected again.
        desk.owner = desk.sign_in_again().await;
        assert_eq!(desk.reconnect().await, desk.computer);
        let refused = desk.sign_in(&late).await;
        assert_eq!(refused, Err(AuthError::Unauthorized), "{by:?}");
        desk.sign_in(&desk.open(SID).await.unwrap()).await.unwrap();
    }
}

#[tokio::test]
async fn the_person_connects_the_computer_again_and_finds_its_sessions() {
    for by in EVERY {
        let mut desk = desk().await;
        let session = desk.open(SID).await.unwrap();
        desk.sign_out(by).await;
        desk.owner = desk.sign_in_again().await;
        // It was new and nobody had seen it, so it is still shown.
        let listed = desk.listed().await.remove(0);
        assert_eq!(listed.state, ComputerState::Disconnected);
        assert!(listed.is_new);

        assert_eq!(desk.reconnect().await, desk.computer);
        let back = desk.open(SID).await.unwrap();
        assert_eq!((back.user_id, back.created), (session.user_id, false));
    }
}

/// A text that a session sent before the sign-out is not trusted after it.
#[tokio::test]
async fn the_profile_of_a_session_says_that_its_computer_was_away() {
    for by in EVERY {
        let mut desk = desk().await;
        let owner = desk.owner.user_id;
        let session = desk.open(SID).await.unwrap().user_id;
        let (_, before) = connection(&desk, owner, session).await;
        desk.sign_out(by).await;
        let gone = (json!(false), Value::Null);
        assert_eq!(connection(&desk, owner, session).await, gone, "{by:?}");

        desk.owner = desk.sign_in_again().await;
        assert_eq!(connection(&desk, owner, session).await, gone, "{by:?}");
        desk.reconnect().await;
        let (is_connected, since) = connection(&desk, owner, session).await;
        assert_eq!(is_connected, true, "{by:?}");
        let time = |at: &Value| chrono::DateTime::parse_from_rfc3339(at.as_str().unwrap()).unwrap();
        assert!(time(&since) > time(&before), "{by:?}");
    }
}

#[tokio::test]
async fn computers_of_others_and_computers_that_ended_before_stay_as_they_are() {
    for by in EVERY {
        let desk = desk().await;
        let other = person(&desk.world, &desk.auth, "other").await;
        let (theirs, unused) = (TestKey::generate(), TestKey::generate());
        let code = grant(&desk.auth, other, &theirs).await;
        connect(&desk.auth, &theirs, &code).await.unwrap();
        desk.leave_unused(90).await;
        desk.auth.end_unused_computers().await.unwrap();
        for (owner, key) in [(other, &theirs), (desk.owner, &unused)] {
            let code = grant(&desk.auth, owner, key).await;
            connect(&desk.auth, key, &code).await.unwrap();
        }
        desk.taken("computer.changed").await;

        desk.sign_out(by).await;

        assert_eq!(desk.taken("computer.changed").await.len(), 1, "{by:?}");
        let refused = desk.open(SID).await.map(|_| ());
        assert_eq!(refused, Err(AuthError::ComputerExpired), "{by:?}");
        let listed = desk.auth.computers_of(other).await.unwrap().remove(0);
        assert_eq!(listed.state, ComputerState::Connected, "{by:?}");
    }
}

#[tokio::test]
async fn a_request_that_waits_ends_with_the_connection() {
    for by in EVERY {
        let desk = desk().await;
        desk.wait_as("Attic").await;
        desk.sign_out(by).await;
        let status = note(&desk.key, "status");
        let connection = desk.auth.connection_of(&status).await;
        assert_eq!(connection, Ok(Connection::Over), "{by:?}");
        assert_eq!(desk.approve().await, Err(AuthError::NotFound), "{by:?}");
        let refused = desk.open(SID).await.map(|_| ());
        assert_eq!(refused, Err(AuthError::ComputerDisconnected), "{by:?}");
    }
}

#[tokio::test]
async fn a_computer_that_connects_at_that_moment_does_not_stay_connected() {
    for by in EVERY {
        for connects_first in [true, false] {
            let desk = desk().await;
            let key = TestKey::generate();
            let code = grant(&desk.auth, desk.owner, &key).await;
            let mut lock = desk.world.pool.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
                .bind(desk.owner.user_id)
                .execute(&mut *lock)
                .await
                .unwrap();
            // PostgreSQL gives the lock to those who wait in the order in which they came.
            let connecting = async {
                wait_for_account_waiters(&desk.world.pool, i64::from(!connects_first)).await;
                connect(&desk.auth, &key, &code).await
            };
            let ending = async {
                wait_for_account_waiters(&desk.world.pool, i64::from(connects_first)).await;
                desk.sign_out(by).await;
            };
            let releasing = async {
                wait_for_account_waiters(&desk.world.pool, 2).await;
                lock.commit().await.unwrap();
            };
            let (connected, (), ()) = tokio::join!(connecting, ending, releasing);

            assert_eq!(connected.is_ok(), connects_first, "{by:?}");
            let token = session_note(&key, SID);
            let opened = desk.auth.open_session(&token, "Fix").await;
            assert!(opened.is_err(), "{by:?}, connects first: {connects_first}");
        }
    }
}

#[tokio::test]
async fn a_request_from_before_the_sign_out_gets_no_code_after_it() {
    for by in EVERY {
        let desk = desk().await;
        // The access token of this caller was checked before the sign-out.
        let before = desk.owner;
        desk.sign_out(by).await;
        let code = desk.auth.computer_enrollment_code(before).await;
        assert_eq!(code.map(|_| ()), Err(AuthError::Unauthorized), "{by:?}");
        let now = desk.sign_in_again().await;
        desk.auth.computer_enrollment_code(now).await.unwrap();
    }
}

#[tokio::test]
async fn the_agents_with_a_key_of_their_own_stay_signed_in() {
    for by in EVERY {
        let (world, auth, router) = key_world().await;
        let key = TestKey::generate();
        let (owner, agent) = enrolled(&world, &auth, &router, &key, "helper").await;
        let sign_in = auth.authenticator("agent-key").unwrap();
        let principal = sign_in.authenticate(&key.assertion(AUDIENCE)).await;
        let principal = principal.unwrap();
        let registration = auth.sign_in_external(&principal, None).await.unwrap();
        by.run(&world, &auth, owner.user_id).await;
        auth.refresh(&agent.refresh_token).await.unwrap();
        // Neither the token of the agent nor its credential belongs to the owner's sign-in.
        let token = registration.registration.token;
        let device = auth.register_device(&token, Uuid::now_v7(), "Worker", "other");
        device.await.unwrap();
        auth.sign_in_external(&principal, None).await.unwrap();
    }
}

#[tokio::test]
async fn the_security_log_says_who_ended_the_computer() {
    capture_logs();
    for by in EVERY {
        let desk = desk().await;
        desk.sign_out(by).await;
        let computer = desk.computer.to_string();
        let ended: Vec<_> = security_events()
            .into_iter()
            .filter(|event| event["event"] == "auth.computer.disconnected")
            .filter(|event| event["computer_id"] == computer.as_str())
            .collect();
        assert_eq!(ended.len(), 1, "{by:?}");
        assert_eq!(ended[0]["by"], by.ended_by());
    }
}
