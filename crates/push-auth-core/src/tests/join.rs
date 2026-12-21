//! Who may join (spec 2026-12-18 invitations and admins): a new person under each join
//! policy, against a real PostgreSQL (Docker must be running). A refused join leaves
//! nothing behind, and a join that fails for another reason leaves the code waiting.

use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use super::agents::{caller, principal as app_principal, setup};
use super::{
    FakeIdentity, Offer, World, capture_logs, captured_logs, entra_user, fake_token,
    security_events, world_with, world_with_policy,
};
use crate::entra::EntraIdentity;
use crate::entra::testing::TENANT;
use crate::external::NewAccount;
use crate::invitations::{InvitationState, MAX_CODE_CHARS};
use crate::{AuthError, JoinPolicy, Principal, Tokens};

/// The client every request comes from, as the ingress reports it.
const CLIENT_IP: &str = "198.51.100.7";

/// Somebody who never signed in before.
fn newcomer() -> Principal {
    identity(Uuid::now_v7())
}

fn identity(object_id: Uuid) -> Principal {
    EntraIdentity {
        tenant_id: TENANT.parse().unwrap(),
        object_id,
        name: Some("Nadia".to_owned()),
        email: None,
    }
    .principal(Map::new())
}

fn with_code(code: &str) -> NewAccount<'_> {
    NewAccount {
        handle: None,
        invitation_code: Some(code),
    }
}

async fn invite_world() -> World {
    world_with_policy(Offer::Entra, JoinPolicy::Invite).await
}

/// What a join writes, counted.
#[derive(Debug, PartialEq, Eq)]
struct Written {
    accounts: i64,
    identities: i64,
    events: usize,
}

impl Written {
    /// One more account, its identity and its `user.verified` event.
    fn and_one_join(self) -> Self {
        Self {
            accounts: self.accounts + 1,
            identities: self.identities + 1,
            events: self.events + 1,
        }
    }
}

impl World {
    async fn written(&self) -> Written {
        Written {
            accounts: self.accounts().await,
            identities: self.count("auth.external_identity").await,
            events: self.outbox().await.len(),
        }
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// A person with a device who joined before the policy was `invite`.
    async fn member(&self, object_id: Uuid) -> Tokens {
        let open = self.auth.clone().with_join_policy(JoinPolicy::Open);
        entra_user(&open, object_id).await
    }

    async fn join(&self, principal: &Principal, code: &str) -> Result<Uuid, AuthError> {
        let joined = self.auth.join_external(principal, with_code(code)).await?;
        Ok(joined.user_id)
    }
}

#[tokio::test]
async fn open_without_a_code_makes_an_account_as_today() {
    let world = world_with_policy(Offer::Entra, JoinPolicy::Open).await;
    let before = world.written().await;
    world
        .auth
        .join_external(&newcomer(), NewAccount::default())
        .await
        .unwrap();
    let after_one = before.and_one_join();
    assert_eq!(world.written().await, after_one);
    world
        .auth
        .sign_in_external(&newcomer(), Some("nadia"))
        .await
        .unwrap();
    assert_eq!(world.written().await, after_one.and_one_join());
}

/// auth-svc refuses to start with both; a program that embeds the service has only this.
#[tokio::test]
async fn invite_refuses_a_password_signup_like_a_missing_invitation() {
    capture_logs();
    let world = world_with_policy(Offer::Password, JoinPolicy::Invite).await;
    let before = world.written().await;
    let body = json!({
        "email": "nadia@example.com",
        "password": "correct horse",
        "handle": "nadia",
        "display_name": "Nadia",
    });
    let (status, _, answer) = sign_in(&world, "signup", body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "invitation_required");
    assert_eq!(world.written().await, before);
    assert!(security_events().iter().any(|event| {
        event["event"] == "auth.join.refused" && event["route"] == "/v1/auth/signup"
    }));

    let world = world.under(JoinPolicy::Open);
    let (status, _, answer) = sign_in(&world, "signup", body).await;
    assert!(status.is_success(), "{status} {answer}");
    assert_eq!(world.accounts().await, before.accounts + 1);
}

#[tokio::test]
async fn open_ignores_and_does_not_claim_a_code() {
    let world = world_with_policy(Offer::Entra, JoinPolicy::Open).await;
    let invitation = world.invitation().await;
    let overlong = "a".repeat(MAX_CODE_CHARS + 1);
    for code in [invitation.code.as_str(), "never-made", &overlong] {
        world.join(&newcomer(), code).await.unwrap();
    }
    assert_eq!(
        world.state(invitation.invitation_id).await,
        InvitationState::Waiting
    );
}

#[tokio::test]
async fn invite_without_a_code_is_invitation_required_and_writes_nothing() {
    let (world, auth, _, owner) = setup().await;
    auth.reserve_agent(caller(&owner), "stale_agent", "Stale")
        .await
        .unwrap();
    sqlx::query("UPDATE auth.agent_enrollment SET expires_at = now() - interval '1 second'")
        .execute(&world.pool)
        .await
        .unwrap();
    let world = world.under(JoinPolicy::Invite);
    let before = world.written().await;

    let refused = world
        .auth
        .join_external(&newcomer(), NewAccount::default())
        .await;
    assert_eq!(refused.err(), Some(AuthError::InvitationRequired));
    let refused = world.auth.sign_in_external(&newcomer(), None).await;
    assert_eq!(refused.err(), Some(AuthError::InvitationRequired));
    let refused = world
        .auth
        .sign_in_external_device(&newcomer(), None, Uuid::now_v7())
        .await;
    assert_eq!(refused.err(), Some(AuthError::InvitationRequired));

    assert_eq!(world.written().await, before);
    assert_eq!(
        world.count("auth.agent_enrollment").await,
        1,
        "the stale reservation was not cleaned up"
    );
}

#[tokio::test]
async fn invite_refuses_unknown_used_expired_revoked_and_65_character_codes() {
    let world = invite_world().await;
    let used = world.invitation().await;
    world.join(&newcomer(), &used.code).await.unwrap();
    let expired = world.invitation().await;
    world.expire(expired.invitation_id).await;
    let revoked = world.invitation().await;
    world
        .auth
        .revoke_invitation(revoked.invitation_id)
        .await
        .unwrap();
    let overlong = "a".repeat(MAX_CODE_CHARS + 1);
    let before = world.written().await;
    for (code, why) in [
        ("never-made", "unknown"),
        ("", "empty"),
        (used.code.as_str(), "used"),
        (expired.code.as_str(), "expired"),
        (revoked.code.as_str(), "revoked"),
        (overlong.as_str(), "65 characters"),
    ] {
        let refused = world.join(&newcomer(), code).await;
        assert_eq!(refused, Err(AuthError::InvitationInvalid), "{why}");
        assert_eq!(world.written().await, before, "{why}");
    }
}

#[tokio::test]
async fn invite_with_a_valid_code_makes_the_account_and_uses_the_code() {
    capture_logs();
    let world = invite_world().await;
    let admin = world.member(Uuid::now_v7()).await.user_id;
    let invitation = world.invitation_by(Some(admin)).await;
    let before = world.written().await;

    let user_id = world.join(&newcomer(), &invitation.code).await.unwrap();

    assert_eq!(world.written().await, before.and_one_join());
    let row = world.stored(invitation.invitation_id).await;
    assert_eq!(row["used_by"], json!(user_id));
    assert_eq!(row["code_hash"], Value::Null);
    let events = security_events();
    let joined: Vec<&Value> = events
        .iter()
        .filter(|event| {
            event["event"] == "auth.join.invited" && event["user_id"] == json!(user_id.to_string())
        })
        .collect();
    assert_eq!(joined.len(), 1, "{joined:?}");
    assert_eq!(
        joined[0]["invitation_id"],
        json!(invitation.invitation_id.to_string())
    );
    assert_eq!(joined[0]["created_by"], json!(admin.to_string()));
    assert!(
        !captured_logs().contains(&invitation.code),
        "a log line holds the code"
    );
}

#[test]
fn a_new_account_never_prints_its_code() {
    let printed = format!("{:?}", with_code("secret-code"));
    assert!(!printed.contains("secret-code"), "{printed}");
}

#[tokio::test]
async fn a_taken_handle_answers_handle_taken_and_keeps_the_code_waiting() {
    let world = invite_world().await;
    let first = world.invitation().await;
    let second = world.invitation().await;
    let named = |code| NewAccount {
        handle: Some("nadia"),
        invitation_code: Some(code),
    };
    world
        .auth
        .join_external(&newcomer(), named(&first.code))
        .await
        .unwrap();
    let before = world.written().await;
    let refused = world
        .auth
        .join_external(&newcomer(), named(&second.code))
        .await;
    assert_eq!(refused.err(), Some(AuthError::HandleTaken));
    assert_eq!(world.written().await, before);
    assert_eq!(
        world.state(second.invitation_id).await,
        InvitationState::Waiting
    );
}

/// The event is written after the claim, so a database that refuses it fails the join at
/// its last step.
#[tokio::test]
async fn a_join_that_fails_after_the_claim_gives_the_code_back() {
    let world = invite_world().await;
    let invitation = world.invitation().await;
    let person = newcomer();
    let before = world.written().await;
    let change_outbox = async |change: &str| {
        sqlx::query(&format!("ALTER TABLE auth.outbox {change}"))
            .execute(&world.pool)
            .await
            .unwrap();
    };
    change_outbox("ADD CONSTRAINT refuse_all CHECK (false) NOT VALID").await;
    let failed = world.join(&person, &invitation.code).await;
    assert_eq!(failed, Err(AuthError::Unavailable));
    assert_eq!(world.written().await, before);
    assert_eq!(
        world.state(invitation.invitation_id).await,
        InvitationState::Waiting
    );

    change_outbox("DROP CONSTRAINT refuse_all").await;
    world.join(&person, &invitation.code).await.unwrap();
    assert_eq!(world.written().await, before.and_one_join());
}

#[tokio::test]
async fn two_identities_racing_one_code_make_one_account() {
    let world = invite_world().await;
    let invitation = world.invitation().await;
    let before = world.written().await;
    let (first, second) = (newcomer(), newcomer());
    let (first, second) = tokio::join!(
        world.join(&first, &invitation.code),
        world.join(&second, &invitation.code)
    );
    let winner = match (&first, &second) {
        (Ok(user_id), Err(AuthError::InvitationInvalid))
        | (Err(AuthError::InvitationInvalid), Ok(user_id)) => *user_id,
        answers => panic!("one joins and one is refused, got {answers:?}"),
    };
    assert_eq!(world.written().await, before.and_one_join());
    let row = world.stored(invitation.invitation_id).await;
    assert_eq!(row["used_by"], json!(winner));
}

/// Two tabs of one person: the loser's claim is rolled back and it finds the account.
#[tokio::test]
async fn one_identity_racing_itself_with_one_code_gets_one_account() {
    let world = invite_world().await;
    for _ in 0..10 {
        let invitation = world.invitation().await;
        let person = newcomer();
        let before = world.written().await;
        let (first, second) = tokio::join!(
            world.join(&person, &invitation.code),
            world.join(&person, &invitation.code)
        );
        let user_id = first.unwrap();
        assert_eq!(second, Ok(user_id));
        assert_eq!(world.written().await, before.and_one_join());
        let row = world.stored(invitation.invitation_id).await;
        assert_eq!(row["used_by"], json!(user_id));
    }
}

/// Makes every insert of an external identity wait for the advisory lock
/// [`IDENTITY_INSERT_GATE`], after PostgreSQL looked for a conflict and before it writes to a
/// unique key. The gate is an index, and PostgreSQL fills indexes in the order they were
/// made: so the two unique keys are made again after it, in the order of the migrations.
const GATE_IDENTITY_INSERTS: &str = "
    CREATE FUNCTION auth.test_gate(uuid) RETURNS uuid LANGUAGE plpgsql IMMUTABLE AS $$
    BEGIN
        PERFORM pg_advisory_xact_lock_shared(7);
        RETURN $1;
    END $$;
    ALTER TABLE auth.external_identity
        DROP CONSTRAINT external_identity_provider_tenant_id_subject_key,
        DROP CONSTRAINT external_identity_provider_issuer_subject_key;
    CREATE INDEX test_gate ON auth.external_identity (auth.test_gate(identity_id));
    ALTER TABLE auth.external_identity
        ADD CONSTRAINT external_identity_provider_tenant_id_subject_key
        UNIQUE (provider, tenant_id, subject);
    ALTER TABLE auth.external_identity
        ADD CONSTRAINT external_identity_provider_issuer_subject_key
        UNIQUE (provider, issuer, subject);";

/// The advisory lock in [`GATE_IDENTITY_INSERTS`].
const IDENTITY_INSERT_GATE: i64 = 7;

/// Waits until `count` inserts stand at the gate.
async fn wait_at_the_gate(pool: &sqlx::PgPool, count: i64) {
    let arrived = async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting == count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), arrived)
        .await
        .expect("the inserts reach the gate");
}

/// The race above at its narrowest: neither sign-in sees the other when it looks for a
/// conflict, so they meet at the unique keys. The key on `tenant_id` comes first there.
#[tokio::test]
async fn two_first_sign_ins_that_meet_at_the_unique_keys_get_one_account() {
    let world = invite_world().await;
    sqlx::raw_sql(GATE_IDENTITY_INSERTS)
        .execute(&world.pool)
        .await
        .unwrap();
    let invitation = world.invitation().await;
    let person = newcomer();
    let before = world.written().await;

    let mut gate = world.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(IDENTITY_INSERT_GATE)
        .execute(&mut *gate)
        .await
        .unwrap();
    let open_the_gate = async {
        wait_at_the_gate(&world.pool, 2).await;
        gate.commit().await.unwrap();
    };
    let (first, second, ()) = tokio::join!(
        world.join(&person, &invitation.code),
        world.join(&person, &invitation.code),
        open_the_gate
    );

    let user_id = first.unwrap();
    assert_eq!(second, Ok(user_id));
    assert_eq!(world.written().await, before.and_one_join());
    let row = world.stored(invitation.invitation_id).await;
    assert_eq!(row["used_by"], json!(user_id));
}

#[tokio::test]
async fn a_revoke_racing_a_claim_ends_in_exactly_one_state() {
    let world = invite_world().await;
    for round in 0..20 {
        let invitation = world.invitation().await;
        let person = newcomer();
        let before = world.written().await;
        // A join needs several round trips before its claim, so the revoke starts a
        // little later each time to meet it at different steps.
        let revoke = async {
            tokio::time::sleep(Duration::from_millis(round)).await;
            world.auth.revoke_invitation(invitation.invitation_id).await
        };
        let (joined, revoked) = tokio::join!(world.join(&person, &invitation.code), revoke);
        let state = world.state(invitation.invitation_id).await;
        assert_eq!(revoked.unwrap().state, state, "round {round}");
        match joined {
            Ok(_) => {
                assert_eq!(state, InvitationState::Used, "round {round}");
                assert_eq!(world.written().await, before.and_one_join());
            }
            Err(error) => {
                assert_eq!(error, AuthError::InvitationInvalid, "round {round}");
                assert_eq!(state, InvitationState::Revoked, "round {round}");
                assert_eq!(world.written().await, before);
            }
        }
    }
}

#[tokio::test]
async fn an_existing_account_ignores_a_code_and_leaves_it_waiting() {
    let world = invite_world().await;
    let object_id = Uuid::now_v7();
    let member = world.member(object_id).await;
    let person = identity(object_id);
    let invitation = world.invitation().await;
    let overlong = "a".repeat(MAX_CODE_CHARS + 1);
    let before = world.written().await;
    for invitation_code in [None, Some(invitation.code.as_str()), Some(&overlong)] {
        let account = NewAccount {
            handle: None,
            invitation_code,
        };
        let signed_in = world.auth.join_external(&person, account).await.unwrap();
        assert_eq!(signed_in.user_id, member.user_id);
        let tokens = world
            .auth
            .join_external_device(&person, account, member.device_id)
            .await
            .unwrap();
        assert_eq!(tokens.user_id, member.user_id);
    }
    assert_eq!(world.written().await, before);
    assert_eq!(
        world.state(invitation.invitation_id).await,
        InvitationState::Waiting
    );
}

#[tokio::test]
async fn an_agent_reserves_and_enrols_under_invite() {
    let (_world, auth, _, owner) = setup().await;
    let auth = auth.with_join_policy(JoinPolicy::Invite);
    let reservation = auth
        .reserve_agent(caller(&owner), "invited_agent", "Agent")
        .await
        .unwrap();
    let app = app_principal(Uuid::new_v4());
    let enrolled = auth
        .enroll_agent(&app, &reservation.enrollment_code)
        .await
        .unwrap();
    assert_eq!(enrolled.user_id, reservation.user_id);
    let again = auth.sign_in_external(&app, None).await.unwrap();
    assert_eq!(again.user_id, reservation.user_id);
}

#[tokio::test]
async fn a_new_identity_with_a_stale_device_and_a_valid_code_is_made_then_device_not_found() {
    let world = invite_world().await;
    let invitation = world.invitation().await;
    let person = newcomer();
    let before = world.written().await;
    let answer = world
        .auth
        .join_external_device(&person, with_code(&invitation.code), Uuid::now_v7())
        .await;
    assert_eq!(answer.err(), Some(AuthError::DeviceNotFound));
    assert_eq!(world.written().await, before.and_one_join());
    // The retry without the device finds the account; the used code does no harm.
    let user_id = world.join(&person, &invitation.code).await.unwrap();
    let row = world.stored(invitation.invitation_id).await;
    assert_eq!(row["used_by"], json!(user_id));
}

/// `POST /v1/auth/{provider}` with `body`.
async fn sign_in(world: &World, provider: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/auth/{provider}"))
        .header("x-real-ip", CLIENT_IP)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = world.router.clone().oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_code_in_the_body_lets_a_new_person_in() {
    let world = invite_world().await;
    let invitation = world.invitation().await;
    let token = world.stub.token(&Uuid::now_v7().to_string());
    let body = json!({
        "token": token,
        "invitation_code": invitation.code,
        "device_id": Uuid::now_v7(),
    });
    let (status, _, answer) = sign_in(&world, "entra", body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "device_not_found");
    let body = json!({"token": token, "invitation_code": invitation.code});
    let (status, _, answer) = sign_in(&world, "entra", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let row = world.stored(invitation.invitation_id).await;
    assert_eq!(row["used_by"], answer["user_id"]);
}

#[tokio::test]
async fn invitation_code_with_enrollment_code_is_bad_body() {
    let world = invite_world().await;
    let invitation = world.invitation().await;
    let before = world.written().await;
    let body = json!({
        "token": world.stub.token(&Uuid::now_v7().to_string()),
        "invitation_code": invitation.code,
        "enrollment_code": "any",
    });
    let (status, _, answer) = sign_in(&world, "entra", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid");
    assert_eq!(
        answer["error"]["message"],
        crate::api::bad_body().to_string()
    );
    assert_eq!(world.written().await, before);
    assert_eq!(
        world.state(invitation.invitation_id).await,
        InvitationState::Waiting
    );
}

#[tokio::test]
async fn a_refusal_is_403_with_the_code_and_logs_auth_join_refused() {
    capture_logs();
    let provider = format!("join-{}", &Uuid::new_v4().simple().to_string()[..8]);
    let world = world_with(Offer::Entra, Some(FakeIdentity::new(&provider)), None)
        .await
        .under(JoinPolicy::Invite);
    let secret = format!("wrong-{}", Uuid::new_v4());
    let entra_token = world.stub.token(&Uuid::now_v7().to_string());
    let fake = fake_token("https://id.example.com", "s-1", "", "");
    for (route, token) in [("entra", &entra_token), (&provider, &fake)] {
        for (body, code) in [
            (json!({"token": token}), "invitation_required"),
            (
                json!({"token": token, "invitation_code": secret}),
                "invitation_invalid",
            ),
        ] {
            let (status, headers, answer) = sign_in(&world, route, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
            assert_eq!(answer["error"]["code"], code);
            assert!(!headers.contains_key("www-authenticate"));
            assert!(!answer.to_string().contains(&secret));
            let path = format!("/v1/auth/{route}");
            assert!(
                security_events().iter().any(|event| {
                    event["event"] == "auth.join.refused"
                        && event["code"] == code
                        && event["route"] == path.as_str()
                        && event["ip"] == CLIENT_IP
                }),
                "{path} {code}"
            );
        }
        assert_eq!(world.accounts().await, 0);
    }
    assert!(
        !captured_logs().contains(&secret),
        "a log line holds the code"
    );
}
