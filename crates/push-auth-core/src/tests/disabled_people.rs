//! The operator disables and enables a person (spec 2026-12-18 invitations and admins,
//! 7.4a), and every check that means "enabled" refuses a disabled one, against a real
//! PostgreSQL (Docker must be running).

use std::time::Duration;

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin_routes::{agent_token, insert_agent};
use super::agents::{call, caller, principal, setup, wait_for_account_waiters};
use super::operator_accounts::{agent_of, handle_of, operate, operator, public_api};
use super::{Offer, World, capture_logs, entra_user, security_events, world};
use crate::entra::EntraIdentity;
use crate::entra::testing::TENANT;
use crate::external::ExternalRegistration;
use crate::invitations::{InvitationRequest, InvitationState};
use crate::people::Disabled;
use crate::{AuthError, Tokens};

const DISABLE: &str = "/v1/admin/users/disable";
const ADMIN: &str = "/v1/admin/users/admin";
const ENABLE: &str = "/v1/admin/users/enable";

impl World {
    /// Sets `disabled_at` and nothing else: the devices stay active, so only a check of
    /// `disabled_at` itself can refuse the person.
    pub(super) async fn disable_by_sql(&self, user_id: Uuid) {
        sqlx::query("UPDATE auth.user_account SET disabled_at = now() WHERE user_id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn sign_in_again(&self, object_id: Uuid) -> Result<ExternalRegistration, AuthError> {
        let identity = EntraIdentity {
            tenant_id: TENANT.parse().unwrap(),
            object_id,
            name: Some("Erin".to_owned()),
            email: None,
        };
        let principal = identity.principal(serde_json::Map::new());
        self.auth.sign_in_external(&principal, None).await
    }

    /// The devices `device.revoked` named, sorted.
    async fn revoked_devices(&self) -> Vec<Value> {
        let mut devices: Vec<Value> = self
            .outbox()
            .await
            .into_iter()
            .filter(|(kind, _)| kind == "device.revoked")
            .map(|(_, payload)| payload["device_id"].clone())
            .collect();
        devices.sort_by_key(Value::to_string);
        devices
    }

    /// The agents the worker's reconciliation would treat as deleted (migration 0012).
    async fn agents_to_reconcile(&self) -> Vec<Uuid> {
        sqlx::query_scalar("SELECT user_id FROM auth.deleted_agents_after(NULL, 100)")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// When the person was disabled, and whether they are an admin.
    async fn standing(&self, user_id: Uuid) -> (Option<DateTime<Utc>>, bool) {
        sqlx::query_as("SELECT disabled_at, is_admin FROM auth.user_account WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// A person with a device, whose `disabled_at` can be set by SQL.
async fn person() -> (World, Tokens) {
    let world = world(Offer::Entra).await;
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    (world, person)
}

#[tokio::test]
async fn disable_ends_every_session() {
    capture_logs();
    let world = world(Offer::Entra).await;
    let object_id = Uuid::now_v7();
    let first = entra_user(&world.auth, object_id).await;
    let second = entra_user(&world.auth, object_id).await;
    let other = entra_user(&world.auth, Uuid::now_v7()).await;
    let handle = handle_of(&world, &first).await;

    let body = json!({"handle": handle});
    let (status, answer) = operate(&operator(&world), "POST", DISABLE, body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (disabled_at, _) = world.standing(first.user_id).await;
    let expected = Disabled {
        user_id: first.user_id,
        handle,
        disabled_at: disabled_at.expect("the person is disabled"),
        devices_revoked: 2,
        was_admin: false,
        invitations_revoked: 0,
    };
    assert_eq!(answer, expected.to_json());
    assert_eq!(answer.as_object().unwrap().len(), 4);

    let refused = world.sign_in_again(object_id).await;
    assert_eq!(refused.err(), Some(AuthError::SignInNotPermitted));
    let mut devices = Vec::new();
    for tokens in [&first, &second] {
        let refused = world.auth.authenticate(&tokens.access_token).await;
        assert_eq!(refused, Err(AuthError::Unauthorized));
        let refused = world.auth.refresh(&tokens.refresh_token).await;
        assert_eq!(refused.err(), Some(AuthError::Unauthorized));
        devices.push(json!(tokens.device_id));
    }
    devices.sort_by_key(Value::to_string);
    assert_eq!(world.revoked_devices().await, devices);
    world.auth.authenticate(&other.access_token).await.unwrap();

    let event = security_events()
        .into_iter()
        .find(|event| {
            event["event"] == "auth.admin.user_disabled"
                && event["user_id"] == first.user_id.to_string()
        })
        .expect("the change is audited");
    assert_eq!(event["devices_revoked"], 2);
    assert_eq!(event["selector"], "handle");
}

#[tokio::test]
async fn disable_clears_the_flag_and_revokes_their_waiting_invitations_only() {
    let (world, admin) = person().await;
    let other = entra_user(&world.auth, Uuid::now_v7()).await.user_id;
    let waiting = world.invitation_by(Some(admin.user_id)).await;
    let used = world.invitation_by(Some(admin.user_id)).await;
    world.claim(&used.code, other).await.unwrap();
    let kept = world.invitation_by(Some(other)).await;
    assert_eq!(world.standing(admin.user_id).await, (None, true));

    world.auth.disable_person(admin.user_id).await.unwrap();

    assert!(!world.standing(admin.user_id).await.1, "no longer an admin");
    assert!(world.standing(other).await.1, "the other admin stays one");
    for (invitation, state) in [
        (waiting, InvitationState::Revoked),
        (used, InvitationState::Used),
        (kept, InvitationState::Waiting),
    ] {
        assert_eq!(world.state(invitation.invitation_id).await, state);
    }
}

#[tokio::test]
async fn the_disable_line_says_what_else_it_ended() {
    capture_logs();
    let (world, admin) = person().await;
    world.invitation_by(Some(admin.user_id)).await;
    world.invitation_by(Some(admin.user_id)).await;
    let body = json!({"user_id": admin.user_id});
    for _ in 0..2 {
        let (status, answer) = operate(&operator(&world), "POST", DISABLE, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let ended: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["event"] == "auth.admin.user_disabled")
        .filter(|event| event["user_id"] == admin.user_id.to_string())
        .map(|event| {
            json!([
                event["actor"],
                event["admin_flag_cleared"],
                event["invitations_revoked"]
            ])
        })
        .collect();
    assert_eq!(
        ended,
        [
            json!(["admin_token", true, 2]),
            json!(["admin_token", false, 0])
        ]
    );
}

#[tokio::test]
async fn disable_writes_no_user_deleted_and_twice_changes_nothing() {
    let (world, person) = person().await;
    let first = world.auth.disable_person(person.user_id).await.unwrap();
    assert_eq!(first.devices_revoked, 1);
    let events = world.outbox().await;
    assert!(events.iter().all(|(kind, _)| kind != "user.deleted"));

    let second = world.auth.disable_person(person.user_id).await.unwrap();
    assert_eq!(second.disabled_at, first.disabled_at);
    assert_eq!(second.handle, first.handle);
    assert_eq!(second.devices_revoked, 0);
    assert_eq!(world.outbox().await, events);
}

#[tokio::test]
async fn an_agent_cannot_be_disabled_or_enabled_here() {
    let (world, owner) = person().await;
    let agent = agent_of(&world, owner.user_id).await;
    let router = operator(&world);
    for disabled in [false, true] {
        if disabled {
            world.disable_by_sql(agent).await;
        }
        let before = world.standing(agent).await;
        for uri in [DISABLE, ENABLE] {
            let (status, answer) = operate(&router, "POST", uri, json!({"user_id": agent})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {answer}");
            assert_eq!(answer["error"]["code"], "invalid");
            let message = answer["error"]["message"].as_str().unwrap();
            assert!(
                message.contains("an agent is deleted, not disabled: use delete-agent"),
                "{message}"
            );
            assert_eq!(world.standing(agent).await, before, "{uri}");
        }
    }
}

/// The worker takes a verified agent with `disabled_at` for a deleted one and hides its
/// chats (docs/deleted-accounts.md), so no operator route may set it on a live agent.
#[tokio::test]
async fn no_operator_route_makes_a_live_agent_look_deleted() {
    let (world, auth, _, owner) = setup().await;
    let agent = agent_token(&auth, &owner).await;
    let deleted = insert_agent(&world.pool, owner.user_id, "deleted_bot", true, true).await;
    let router = operator(&world);
    for (uri, account, expected) in [
        (DISABLE, agent.user_id, StatusCode::BAD_REQUEST),
        (DISABLE, owner.user_id, StatusCode::OK),
        (ENABLE, owner.user_id, StatusCode::OK),
    ] {
        let (status, answer) = operate(&router, "POST", uri, json!({"user_id": account})).await;
        assert_eq!(status, expected, "{uri} {answer}");
        assert_eq!(world.standing(agent.user_id).await, (None, false), "{uri}");
        auth.authenticate(&agent.access_token).await.unwrap();
        assert_eq!(world.agents_to_reconcile().await, [deleted], "{uri}");
    }
    assert!(
        world
            .outbox()
            .await
            .iter()
            .all(|(kind, _)| kind != "user.deleted")
    );
}

/// An old app account says `kind = 'user'` and has no owner who could delete it.
#[tokio::test]
async fn an_old_app_account_can_be_disabled() {
    let (world, app) = person().await;
    sqlx::query("UPDATE auth.external_identity SET provider = 'entra-app' WHERE user_id = $1")
        .bind(app.user_id)
        .execute(&world.pool)
        .await
        .unwrap();
    let disabled = world.auth.disable_person(app.user_id).await.unwrap();
    assert_eq!(disabled.devices_revoked, 1);
}

#[tokio::test]
async fn enable_lets_the_person_sign_in_on_a_new_device_with_the_flag_off() {
    capture_logs();
    let world = world(Offer::Entra).await;
    let object_id = Uuid::now_v7();
    let person = entra_user(&world.auth, object_id).await;
    let (user_id, handle) = (person.user_id, handle_of(&world, &person).await);
    world.auth.set_admin_flag(user_id, true).await.unwrap();
    world.auth.disable_person(user_id).await.unwrap();

    let body = json!({"user_id": user_id});
    let (status, answer) = operate(&operator(&world), "POST", ENABLE, body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let expected = json!({"user_id": user_id, "handle": handle, "disabled_at": null});
    assert_eq!(answer, expected);
    assert_eq!(world.standing(user_id).await, (None, false));
    let old = world.auth.authenticate(&person.access_token).await;
    assert_eq!(old, Err(AuthError::Unauthorized), "devices stay revoked");

    let again = entra_user(&world.auth, object_id).await;
    assert_eq!(again.user_id, user_id);
    assert_ne!(again.device_id, person.device_id);
    world.auth.authenticate(&again.access_token).await.unwrap();
    assert!(security_events().iter().any(|event| {
        event["event"] == "auth.admin.user_enabled"
            && event["user_id"] == user_id.to_string()
            && event["selector"] == "user_id"
            && event["actor"] == "admin_token"
    }));
}

#[tokio::test]
async fn disable_and_enable_take_one_selector_of_a_known_account() {
    let world = world(Offer::Entra).await;
    let router = operator(&world);
    for uri in [DISABLE, ENABLE] {
        for (body, expected) in [
            (json!({}), StatusCode::BAD_REQUEST),
            (
                json!({"handle": "nadia", "user_id": Uuid::now_v7()}),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({"handle": "nadia", "extra": 1}),
                StatusCode::BAD_REQUEST,
            ),
            (json!({"handle": "nobody_here"}), StatusCode::NOT_FOUND),
        ] {
            let (status, answer) = operate(&router, "POST", uri, body).await;
            assert_eq!(status, expected, "{uri} {answer}");
        }
    }
    let unknown = world.auth.disable_person(Uuid::now_v7()).await;
    assert_eq!(unknown.err(), Some(AuthError::UserNotFound));
}

#[tokio::test]
async fn own_profile_refuses_a_disabled_person() {
    let (world, person) = person().await;
    world.auth.own_profile(caller(&person)).await.unwrap();
    world.disable_by_sql(person.user_id).await;
    let refused = world.auth.own_profile(caller(&person)).await;
    assert_eq!(refused.err(), Some(AuthError::Unauthorized));
}

#[tokio::test]
async fn owns_agent_is_false_for_a_disabled_owner() {
    let (world, owner) = person().await;
    let agent = agent_of(&world, owner.user_id).await;
    assert_eq!(world.auth.owns_agent(owner.user_id, agent).await, Ok(true));
    world.disable_by_sql(owner.user_id).await;
    assert_eq!(world.auth.owns_agent(owner.user_id, agent).await, Ok(false));
}

#[tokio::test]
async fn authenticate_refuses_a_disabled_person() {
    let (world, person) = person().await;
    world.auth.authenticate(&person.access_token).await.unwrap();
    world.disable_by_sql(person.user_id).await;
    let refused = world.auth.authenticate(&person.access_token).await;
    assert_eq!(refused, Err(AuthError::Unauthorized));
}

#[tokio::test]
async fn lock_enabled_account_refuses_a_disabled_person() {
    let (world, person) = person().await;
    let lock = async || {
        let mut transaction = world.pool.begin().await.unwrap();
        world
            .auth
            .lock_enabled_account(&mut transaction, person.user_id)
            .await
    };
    assert_eq!(lock().await, Ok(()));
    world.disable_by_sql(person.user_id).await;
    assert_eq!(lock().await, Err(AuthError::Unauthorized));
}

#[tokio::test]
async fn the_agent_list_refuses_a_disabled_owner() {
    let (world, owner) = person().await;
    let list = || {
        call(
            &world.router,
            "GET",
            "/v1/agents",
            &owner.access_token,
            json!({}),
        )
    };
    assert_eq!(list().await.0, StatusCode::OK);
    world.disable_by_sql(owner.user_id).await;
    assert_eq!(list().await.0, StatusCode::UNAUTHORIZED);
}

/// The caller is already past `authenticate` here, as in a request that a disable overtakes.
#[tokio::test]
async fn the_owner_check_of_agents_refuses_a_disabled_person() {
    let (world, owner) = person().await;
    world.auth.owned_agents(caller(&owner)).await.unwrap();
    world.disable_by_sql(owner.user_id).await;
    let refused = world.auth.owned_agents(caller(&owner)).await;
    assert_eq!(refused.err(), Some(AuthError::EnrollmentNotPermitted));
}

#[tokio::test]
async fn a_pending_agent_cannot_enrol_while_its_owner_is_disabled() {
    let (world, auth, _, owner) = setup().await;
    let reservation = auth
        .reserve_agent(caller(&owner), "pending_agent", "Pending")
        .await
        .unwrap();
    let app = principal(Uuid::new_v4());
    auth.disable_person(owner.user_id).await.unwrap();

    let refused = auth.enroll_agent(&app, &reservation.enrollment_code).await;
    assert_eq!(refused.err(), Some(AuthError::EnrollmentInvalid));
    let (identities, devices): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM auth.external_identity WHERE user_id = $1), \
         (SELECT count(*) FROM auth.device WHERE user_id = $1)",
    )
    .bind(reservation.user_id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!((identities, devices), (0, 0));

    // Disabling signed every device out, so the code stays dead: its device is gone.
    auth.enable_person(owner.user_id).await.unwrap();
    let refused = auth.enroll_agent(&app, &reservation.enrollment_code).await;
    assert_eq!(refused.err(), Some(AuthError::EnrollmentInvalid));
}

#[tokio::test]
async fn a_disabled_person_cannot_be_made_admin() {
    let (world, person) = person().await;
    let user_id = person.user_id;
    world.auth.disable_person(user_id).await.unwrap();

    let body = json!({"user_id": user_id, "is_admin": true});
    let (status, answer) = operate(&operator(&world), "POST", ADMIN, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("a disabled person cannot be an admin"),
        "{message}"
    );
    world.auth.set_admin_flag(user_id, false).await.unwrap();

    world.auth.enable_person(user_id).await.unwrap();
    assert_eq!(world.standing(user_id).await, (None, false));
    world.auth.set_admin_flag(user_id, true).await.unwrap();
}

#[tokio::test]
async fn peers_see_a_disabled_person_as_a_deleted_account() {
    let (world, person) = person().await;
    let peer = entra_user(&world.auth, Uuid::now_v7()).await;
    let handle = handle_of(&world, &person).await;
    world.auth.disable_person(person.user_id).await.unwrap();
    let uri = format!("/v1/users?ids={}", person.user_id);
    let token = &peer.access_token;
    let (status, listed) = call(&public_api(&world), "GET", &uri, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["users"][0]["user_id"], person.user_id.to_string());
    assert_eq!(listed["users"][0]["deleted"], true);
    assert!(!listed.to_string().contains(&handle), "{listed}");
}

/// Both orders, forced: each waiter is seen at the account row before the next one starts.
#[tokio::test]
async fn no_waiting_invitation_survives_a_disable_racing_a_create() {
    for disable_first in [true, false] {
        let (world, admin) = person().await;
        let admin = admin.user_id;
        world.auth.set_admin_flag(admin, true).await.unwrap();
        let mut holder = world.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
            .bind(admin)
            .execute(&mut *holder)
            .await
            .unwrap();
        let (disabling, creating) = (world.auth.clone(), world.auth.clone());
        let disable = async move { disabling.disable_person(admin).await };
        let create = async move {
            let request = InvitationRequest::default();
            creating.create_invitation(Some(admin), request).await
        };
        let (disable, create) = if disable_first {
            let disable = tokio::spawn(disable);
            wait_for_account_waiters(&world.pool, 1).await;
            (disable, tokio::spawn(create))
        } else {
            let create = tokio::spawn(create);
            wait_for_account_waiters(&world.pool, 1).await;
            (tokio::spawn(disable), create)
        };
        wait_for_account_waiters(&world.pool, 2).await;
        holder.commit().await.unwrap();
        let (disabled, created) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(disable, create)
        })
        .await
        .expect("the two finish without a lock cycle");
        disabled.unwrap().unwrap();

        let refused = created.unwrap().err();
        let states: Vec<InvitationState> = world
            .auth
            .list_invitations()
            .await
            .unwrap()
            .iter()
            .map(|record| record.state)
            .collect();
        if disable_first {
            assert_eq!(refused, Some(AuthError::NotFound));
            assert_eq!(states, []);
        } else {
            assert_eq!(refused, None);
            assert_eq!(states, [InvitationState::Revoked]);
        }
    }
}
