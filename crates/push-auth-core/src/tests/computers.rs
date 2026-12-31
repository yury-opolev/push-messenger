//! Connecting a computer against a real PostgreSQL.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::agents::caller;
use super::{Offer, World, password_user, world};
use crate::agent_key::testing::TestKey;
use crate::computers::{ComputerSettings, ConnectProof, GrantRequest};
use crate::devices::Caller;
use crate::service::unix_now;
use crate::{Auth, AuthError};

mod approval;
mod changes;
mod life;
mod limits;
mod list;
mod log;
mod names;
mod password_off;
mod routes;
mod sessions;
mod sign_outs;
mod sweep;

const AUDIENCE: &str = "http://push.local";
const VERIFIER: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

async fn computer_world() -> (World, Auth) {
    let world = world(Offer::Password).await;
    let settings = ComputerSettings::for_audience(AUDIENCE);
    let auth = world.auth.clone().with_computers(Some(settings));
    (world, auth)
}

async fn person(world: &World, auth: &Auth, handle: &str) -> Caller {
    caller(&password_user(auth, &world.pool, handle, 1).await[0])
}

fn note(key: &TestKey, act: &str) -> String {
    let now = unix_now();
    key.sign(
        &key.computer_header(),
        &json!({"aud": AUDIENCE, "iat": now, "exp": now + 120,
            "jti": Uuid::new_v4().simple().to_string(), "act": act}),
    )
}

fn session_note(key: &TestKey, sid: &str) -> String {
    let now = unix_now();
    key.sign(
        &key.computer_header(),
        &json!({"aud": AUDIENCE, "iat": now, "exp": now + 120,
            "jti": Uuid::new_v4().simple().to_string(), "act": "session", "sid": sid}),
    )
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn grant(auth: &Auth, owner: Caller, key: &TestKey) -> String {
    let request = GrantRequest {
        name: "Desk",
        key_thumbprint: &key.thumbprint(),
        challenge: &challenge(VERIFIER),
    };
    auth.grant_computer(owner, request).await.unwrap().code
}

async fn connect(auth: &Auth, key: &TestKey, code: &str) -> Result<Uuid, AuthError> {
    let proof = ConnectProof::Granted {
        code,
        verifier: VERIFIER,
    };
    auth.connect_computer(&note(key, "connect"), proof).await
}

/// Uses the typed code. The computer waits then, so there is no success.
async fn type_code(auth: &Auth, key: &TestKey, code: &str, name: &str) -> AuthError {
    let proof = ConnectProof::Typed { code, name };
    let answer = auth.connect_computer(&note(key, "connect"), proof).await;
    answer.unwrap_err()
}

async fn age_grants(world: &World, seconds: i32) {
    sqlx::query(
        "UPDATE auth.computer_grant SET expires_at = expires_at - make_interval(secs => $1)",
    )
    .bind(f64::from(seconds))
    .execute(&world.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_granted_code_works_once_with_its_key_and_verifier() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let (key, other) = (TestKey::generate(), TestKey::generate());
    let code = grant(&auth, owner, &key).await;

    assert_eq!(
        connect(&auth, &other, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );
    let wrong = ConnectProof::Granted {
        code: &code,
        verifier: &VERIFIER.replace('A', "B"),
    };
    let refused = auth.connect_computer(&note(&key, "connect"), wrong).await;
    assert_eq!(refused, Err(AuthError::EnrollmentInvalid));

    connect(&auth, &key, &code).await.unwrap();
    assert_eq!(
        connect(&auth, &key, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );
}

#[tokio::test]
async fn a_granted_code_ends_after_two_minutes() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    age_grants(&world, 90).await;
    connect(&auth, &key, &code).await.unwrap();

    let late = TestKey::generate();
    let code = grant(&auth, owner, &late).await;
    age_grants(&world, 120).await;
    assert_eq!(
        connect(&auth, &late, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );
}

#[tokio::test]
async fn a_typed_code_connects_any_key_and_names_the_computer() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = auth.computer_enrollment_code(owner).await.unwrap().code;

    // It is no granted code, so a verifier does not open it.
    assert_eq!(
        connect(&auth, &key, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );
    let used = type_code(&auth, &key, &code, "Server room").await;
    assert_eq!(used, AuthError::ApprovalNeeded);
    let again = type_code(&auth, &key, &code, "Server room").await;
    assert_eq!(again, AuthError::EnrollmentInvalid);

    let waiting = auth.computers_of(owner).await.unwrap().remove(0);
    assert_eq!(waiting.name, "Server room");
    auth.approve_computer(owner, waiting.computer_id, &key.thumbprint())
        .await
        .unwrap();
    assert_eq!(
        auth.computers_of(owner).await.unwrap()[0].name,
        "Server room"
    );
}

#[tokio::test]
async fn a_note_is_for_one_use_and_one_purpose() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    let proof = || ConnectProof::Granted {
        code: &code,
        verifier: VERIFIER,
    };
    for token in [note(&key, "disconnect"), key.assertion(AUDIENCE)] {
        let refused = auth.connect_computer(&token, proof()).await;
        assert_eq!(refused, Err(AuthError::TokenInvalid));
    }
    let token = note(&key, "connect");
    auth.connect_computer(&token, proof()).await.unwrap();
    assert_eq!(
        auth.connect_computer(&token, proof()).await,
        Err(AuthError::TokenInvalid)
    );
}

#[tokio::test]
async fn a_key_belongs_to_one_person_and_connecting_again_keeps_the_computer() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let other = person(&world, &auth, "other").await;
    let key = TestKey::generate();
    let first = connect(&auth, &key, &grant(&auth, owner, &key).await)
        .await
        .unwrap();
    let second = connect(&auth, &key, &grant(&auth, owner, &key).await)
        .await
        .unwrap();
    assert_eq!(first, second);

    let code = grant(&auth, other, &key).await;
    assert_eq!(
        connect(&auth, &key, &code).await,
        Err(AuthError::IdentityInUse)
    );
}

#[tokio::test]
async fn a_code_dies_with_the_device_that_made_it_and_with_its_owner() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    auth.revoke_device(owner, owner.device_id).await.unwrap();
    assert_eq!(
        connect(&auth, &key, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );

    let other = person(&world, &auth, "other").await;
    let code = grant(&auth, other, &key).await;
    sqlx::query("UPDATE auth.user_account SET disabled_at = now() WHERE user_id = $1")
        .bind(other.user_id)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(
        connect(&auth, &key, &code).await,
        Err(AuthError::EnrollmentInvalid)
    );
}

#[tokio::test]
async fn a_password_reset_ends_the_codes_that_wait() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let other = person(&world, &auth, "other").await;
    let key = TestKey::generate();
    let typed = auth.computer_enrollment_code(owner).await.unwrap().code;
    let granted = grant(&auth, owner, &key).await;
    let of_another = auth.computer_enrollment_code(other).await.unwrap().code;

    auth.forgot_password("owner@example.com").await.unwrap();
    let link: String = sqlx::query_scalar(
        "SELECT payload->'params'->>'link' FROM auth.outbox WHERE kind = 'email.send' \
         AND payload->>'to' = 'owner@example.com' ORDER BY created_at DESC, event_id DESC LIMIT 1",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let reset = link.split_once("?token=").unwrap().1;
    auth.reset_password(reset, "battery staple").await.unwrap();

    assert_eq!(
        connect(&auth, &key, &granted).await,
        Err(AuthError::EnrollmentInvalid)
    );
    let refused = type_code(&auth, &key, &typed, "Desk").await;
    assert_eq!(refused, AuthError::EnrollmentInvalid);
    let theirs = type_code(&auth, &key, &of_another, "Desk").await;
    assert_eq!(theirs, AuthError::ApprovalNeeded);
}

#[tokio::test]
async fn a_person_has_at_most_ten_computers() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let mut last = TestKey::generate();
    for _ in 0..10 {
        last = TestKey::generate();
        let code = grant(&auth, owner, &last).await;
        connect(&auth, &last, &code).await.unwrap();
    }
    let one_more = TestKey::generate();
    let code = grant(&auth, owner, &one_more).await;
    let refused = connect(&auth, &one_more, &code).await;
    assert_eq!(refused, Err(AuthError::TooManyComputers { limit: 10 }));
    // A computer that is connected already takes no new place.
    let code = grant(&auth, owner, &last).await;
    connect(&auth, &last, &code).await.unwrap();
}

#[tokio::test]
async fn a_typed_code_ends_after_ten_minutes() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    for (age, expected) in [
        (570, AuthError::ApprovalNeeded),
        (600, AuthError::EnrollmentInvalid),
    ] {
        let code = auth.computer_enrollment_code(owner).await.unwrap().code;
        age_grants(&world, age).await;
        let answer = type_code(&auth, &TestKey::generate(), &code, "Desk").await;
        assert_eq!(answer, expected, "{age} s");
    }
}

#[tokio::test]
async fn a_malformed_grant_is_refused() {
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let good = challenge(VERIFIER);
    let long = "n".repeat(65);
    for (name, key_thumbprint, challenge) in [
        ("", good.as_str(), good.as_str()),
        (long.as_str(), good.as_str(), good.as_str()),
        ("Desk", "short", good.as_str()),
        ("Desk", good.as_str(), "short"),
    ] {
        let request = GrantRequest {
            name,
            key_thumbprint,
            challenge,
        };
        let refused = auth.grant_computer(owner, request).await.map(|_| ());
        assert!(
            matches!(refused, Err(AuthError::Invalid(_))),
            "{name} {refused:?}"
        );
    }
}
