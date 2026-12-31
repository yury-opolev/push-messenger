//! A sign-out everywhere sets a time on the account: what was issued up to then opens nothing.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{FakeIdentity, Offer, World, password_user, world_with};
use crate::entra::EntraIdentity;
use crate::entra::testing::TENANT;
use crate::service::unix_now;
use crate::{AuthError, Principal};

/// The ways to sign a person out everywhere.
#[derive(Debug, Clone, Copy)]
enum SignOut {
    Revoke,
    Disable,
    /// Disabled by a replica that does not know the time yet.
    DisableWithoutTime,
}

const EVERY: [SignOut; 3] = [
    SignOut::Revoke,
    SignOut::Disable,
    SignOut::DisableWithoutTime,
];

impl SignOut {
    async fn run(self, world: &World, user: Uuid) {
        match self {
            Self::Revoke => {
                world.auth.revoke_user_sessions(user).await.unwrap();
                return;
            }
            Self::Disable => {
                world.auth.disable_person(user).await.unwrap();
            }
            Self::DisableWithoutTime => world.disable_by_sql(user).await,
        }
        world.auth.enable_person(user).await.unwrap();
    }
}

/// People of Entra ID and of a provider of one's own, and how each refuses a token.
fn people() -> [(Principal, AuthError); 2] {
    let entra = EntraIdentity {
        tenant_id: TENANT.parse().unwrap(),
        object_id: Uuid::now_v7(),
        name: None,
        email: None,
    };
    let external = Principal {
        provider: "acme".to_owned(),
        issuer: "https://id.acme.test/".to_owned(),
        subject: Uuid::now_v7().to_string(),
        name: None,
        email: None,
        claims: serde_json::Map::new(),
    };
    [
        (
            entra.principal(serde_json::Map::new()),
            AuthError::EntraTokenInvalid,
        ),
        (external, AuthError::TokenInvalid),
    ]
}

fn issued(person: &Principal, at: Value) -> Principal {
    let mut person = person.clone();
    person.claims.insert("iat".to_owned(), at);
    person
}

async fn both_providers() -> World {
    world_with(Offer::Both, Some(FakeIdentity::new("acme")), None).await
}

async fn register(world: &World, token: &str) -> Result<Uuid, AuthError> {
    let device = world
        .auth
        .register_device(token, Uuid::now_v7(), "Laptop", "web");
    device.await.map(|tokens| tokens.device_id)
}

#[tokio::test]
async fn a_registration_token_works_only_until_the_next_sign_out() {
    for by in EVERY {
        let world = both_providers().await;
        for (person, _) in people() {
            let now = || issued(&person, json!(unix_now() + 1));
            let before = world.auth.sign_in_external(&now(), None).await.unwrap();
            by.run(&world, before.user_id).await;
            let refused = register(&world, &before.registration.token).await;
            assert_eq!(refused, Err(AuthError::Unauthorized), "{by:?}");
            let after = world.auth.sign_in_external(&now(), None).await.unwrap();
            assert_eq!(after.user_id, before.user_id);
            register(&world, &after.registration.token).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_registration_token_of_a_password_works_only_until_the_next_sign_out() {
    for by in EVERY {
        let world = both_providers().await;
        let user = password_user(&world.auth, &world.pool, "alice", 1).await[0].user_id;
        let login = async || {
            let login = world.auth.login("alice@example.com", "correct horse");
            login.await.unwrap().token
        };
        let before = login().await;
        by.run(&world, user).await;
        let refused = register(&world, &before).await;
        assert_eq!(refused, Err(AuthError::Unauthorized), "{by:?}");
        register(&world, &login().await).await.unwrap();
    }
}

#[tokio::test]
async fn a_token_of_the_provider_must_be_later_than_the_sign_out() {
    for by in EVERY {
        let world = both_providers().await;
        for (person, refusal) in people() {
            let user = world.auth.sign_in_external(&person, None).await.unwrap();
            by.run(&world, user.user_id).await;
            let old = json!(unix_now() - 10);
            for claims in [old, json!((unix_now() - 10) as f64 + 0.5), Value::Null] {
                let person = issued(&person, claims.clone());
                let refused = world.auth.sign_in_external(&person, None).await;
                assert_eq!(refused.err(), Some(refusal.clone()), "{by:?} {claims}");
                let device = world
                    .auth
                    .sign_in_external_device(&person, None, Uuid::now_v7())
                    .await;
                assert_eq!(device.err(), Some(refusal.clone()), "{by:?} {claims}");
            }
            let new = issued(&person, json!(unix_now() + 1));
            world.auth.sign_in_external(&new, None).await.unwrap();
        }
    }
}

#[tokio::test]
async fn an_account_that_was_never_signed_out_takes_any_token_of_its_provider() {
    let world = both_providers().await;
    for (person, _) in people() {
        let first = world.auth.sign_in_external(&person, None).await.unwrap();
        world.auth.enable_person(first.user_id).await.unwrap();
        for at in [json!(unix_now() - 500), Value::Null] {
            let person = issued(&person, at);
            let signed_in = world.auth.sign_in_external(&person, None).await.unwrap();
            register(&world, &signed_in.registration.token)
                .await
                .unwrap();
        }
    }
}
