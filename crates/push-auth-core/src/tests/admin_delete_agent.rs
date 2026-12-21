//! An admin or the operator deletes an enrolled agent (spec 2026-12-18 invitations and
//! admins, addition of 2026-12-21), by the code the owner's own delete uses, against a real
//! PostgreSQL (Docker must be running).

use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin_routes::{admin, insert_agent, raw};
use super::agents::{call, caller, principal, setup, wait_for_account_waiters};
use super::operator_accounts::operate;
use super::operator_accounts::operator;
use super::{World, capture_logs, entra_user, security_events};
use crate::{Auth, AuthError, Principal, Tokens};

const OPERATOR_DELETE: &str = "/v1/admin/users/delete-agent";

/// A world with an owner, an enabled admin and a way to enrol agents of the owner.
struct Scene {
    world: World,
    auth: Auth,
    router: Router,
    owner: Tokens,
    admin: Tokens,
}

/// An enrolled agent: its first device and the app identity that signs in as it.
struct Enrolled {
    device: Tokens,
    identity: Principal,
}

impl Enrolled {
    fn id(&self) -> Uuid {
        self.device.user_id
    }
}

async fn scene() -> Scene {
    capture_logs();
    let (world, auth, router, owner) = setup().await;
    let admin = admin(&auth).await;
    Scene {
        world,
        auth,
        router,
        owner,
        admin,
    }
}

impl Scene {
    async fn enroll(&self, handle: &str) -> Enrolled {
        let reserved = self
            .auth
            .reserve_agent(caller(&self.owner), handle, "Atlas")
            .await
            .unwrap();
        let identity = principal(Uuid::new_v4());
        let enrolled = self
            .auth
            .enroll_agent(&identity, &reserved.enrollment_code)
            .await
            .unwrap();
        let device = self
            .auth
            .register_device(&enrolled.registration.token, Uuid::now_v7(), "Bot", "other")
            .await
            .unwrap();
        Enrolled { device, identity }
    }

    async fn admin_delete(&self, agent: &str) -> (StatusCode, Vec<u8>) {
        let path = format!("/v1/admin/agents/{agent}");
        raw(&self.router, "DELETE", &path, &self.admin.access_token, "").await
    }

    async fn operator_delete(&self, selector: Value) -> (StatusCode, Value) {
        operate(&operator(&self.world), "POST", OPERATOR_DELETE, selector).await
    }

    async fn outbox_count(&self, kind: &str, agent: Uuid) -> usize {
        self.world
            .outbox()
            .await
            .iter()
            .filter(|(wanted, payload)| wanted == kind && payload["user_id"] == json!(agent))
            .count()
    }

    async fn emails(&self) -> usize {
        let outbox = self.world.outbox().await;
        outbox
            .iter()
            .filter(|(kind, _)| kind == "email.send")
            .count()
    }

    /// Everything the owner's own delete does, seen from outside.
    async fn assert_deleted(&self, agent: &Enrolled) {
        let device = &agent.device;
        assert!(self.auth.authenticate(&device.access_token).await.is_err());
        assert!(self.auth.refresh(&device.refresh_token).await.is_err());
        assert_eq!(self.outbox_count("user.deleted", agent.id()).await, 1);
        assert_eq!(self.outbox_count("device.revoked", agent.id()).await, 1);
        let released: i64 =
            sqlx::query_scalar("SELECT count(*) FROM auth.released_identity WHERE user_id = $1")
                .bind(agent.id())
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
        assert_eq!(released, 1);
        let refused = self.auth.sign_in_external(&agent.identity, None).await;
        assert_eq!(refused.err(), Some(AuthError::SignInNotPermitted));
    }

    async fn disable_owner(&self) {
        self.auth.disable_person(self.owner.user_id).await.unwrap();
    }
}

/// The security lines of `event` that name `agent`.
fn lines(event: &str, agent: Uuid) -> Vec<Value> {
    security_events()
        .into_iter()
        .filter(|line| {
            line["event"] == event
                && (line["agent_id"] == json!(agent) || line["user_id"] == json!(agent))
        })
        .collect()
}

#[tokio::test]
async fn an_admin_deletes_an_agent_of_an_enabled_owner() {
    let scene = scene().await;
    let agent = scene.enroll("atlas").await;

    let (status, body) = scene.admin_delete(&agent.id().to_string()).await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());
    scene.assert_deleted(&agent).await;
    let line = lines("admin.agent.deleted", agent.id());
    assert_eq!(line.len(), 1, "{line:?}");
    assert_eq!(line[0]["user_id"], json!(scene.admin.user_id));
    assert_eq!(line[0]["owner_id"], json!(scene.owner.user_id));
    assert_eq!(line[0]["status"], 204);
}

#[tokio::test]
async fn an_admin_deletes_an_agent_of_a_disabled_owner() {
    let scene = scene().await;
    let agent = scene.enroll("atlas").await;
    scene.disable_owner().await;

    let (status, _) = scene.admin_delete(&agent.id().to_string()).await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    scene.assert_deleted(&agent).await;
    let line = lines("admin.agent.deleted", agent.id());
    assert_eq!(line[0]["owner_id"], json!(scene.owner.user_id));
}

#[tokio::test]
async fn an_enabled_owner_adds_the_agent_again_and_the_old_handle_stays_reserved() {
    let scene = scene().await;
    let agent = scene.enroll("atlas").await;
    scene.admin_delete(&agent.id().to_string()).await;

    let owner = caller(&scene.owner);
    let taken = scene.auth.reserve_agent(owner, "atlas", "Atlas").await;
    assert_eq!(taken.err(), Some(AuthError::HandleTaken));
    let again = scene.auth.reserve_agent(owner, "atlas_two", "Atlas").await;
    let enrolled = scene
        .auth
        .enroll_agent(&agent.identity, &again.unwrap().enrollment_code)
        .await;
    assert!(enrolled.is_ok(), "the freed key enrols again");
}

#[tokio::test]
async fn the_operator_deletes_by_id_or_handle_for_either_kind_of_owner() {
    let scene = scene().await;
    let first = scene.enroll("first_bot").await;
    let second = scene.enroll("second_bot").await;
    let emails_before = scene.emails().await;

    let (status, answer) = scene.operator_delete(json!({"user_id": first.id()})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let expected = json!({"user_id": first.id(), "owner_user_id": scene.owner.user_id});
    assert_eq!(answer, expected);
    scene.disable_owner().await;
    let (status, answer) = scene.operator_delete(json!({"handle": "second_bot"})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["user_id"], json!(second.id()));

    scene.assert_deleted(&first).await;
    scene.assert_deleted(&second).await;
    for (agent, selector) in [(&first, "user_id"), (&second, "handle")] {
        let line = lines("auth.admin.agent_deleted", agent.id());
        assert_eq!(line.len(), 1, "{line:?}");
        assert_eq!(line[0]["actor"], "admin_token");
        assert_eq!(line[0]["owner_user_id"], json!(scene.owner.user_id));
        assert_eq!(line[0]["selector"], selector);
    }
    assert_eq!(
        scene.emails().await,
        emails_before,
        "no notice to the owner"
    );
}

#[tokio::test]
async fn an_admin_gets_404_for_anything_but_an_enrolled_agent() {
    let scene = scene().await;
    let agent = scene.enroll("atlas").await;
    let (refused, same) = raw(
        &scene.router,
        "DELETE",
        &format!("/v1/admin/agents/{}", agent.id()),
        &scene.owner.access_token,
        "",
    )
    .await;
    assert_eq!(refused, StatusCode::NOT_FOUND, "a non-admin");
    let owner_id = scene.owner.user_id;
    let waiting = scene
        .auth
        .reserve_agent(caller(&scene.owner), "waiting", "W");
    let waiting = waiting.await.unwrap().user_id;
    let gone = insert_agent(&scene.world.pool, owner_id, "gone", true, true).await;
    let unknown = Uuid::now_v7();

    for id in [waiting, gone, unknown, owner_id, scene.admin.user_id] {
        let (status, body) = scene.admin_delete(&id.to_string()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert_eq!(body, same, "{id}");
    }
    let (status, body) = scene.admin_delete("not-an-id").await;
    assert_eq!((status, &body), (StatusCode::NOT_FOUND, &same));
    assert!(
        scene
            .auth
            .authenticate(&agent.device.access_token)
            .await
            .is_ok()
    );
    assert_eq!(scene.outbox_count("user.deleted", waiting).await, 0);
    let still: i64 =
        sqlx::query_scalar("SELECT count(*) FROM auth.user_account WHERE user_id = $1")
            .bind(waiting)
            .fetch_one(&scene.world.pool)
            .await
            .unwrap();
    assert_eq!(still, 1, "a waiting agent is left alone");
    let failed = lines("admin.agent.deleted", unknown);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["status"], 404);
    assert_eq!(failed[0]["code"], "not_found");
    assert_eq!(failed[0]["user_id"], json!(scene.admin.user_id));
}

#[tokio::test]
async fn the_operator_refuses_people_and_apps_and_says_what_disable_says_for_the_rest() {
    let scene = scene().await;
    let waiting = scene
        .auth
        .reserve_agent(caller(&scene.owner), "waiting", "W");
    let waiting = waiting.await.unwrap().user_id;
    let gone = insert_agent(&scene.world.pool, scene.owner.user_id, "gone", true, true).await;
    let app = entra_user(&scene.auth, Uuid::now_v7()).await.user_id;
    // Fixture only: a linked-only app account still says `kind = 'user'`.
    sqlx::query("UPDATE auth.external_identity SET provider = 'entra-app' WHERE user_id = $1")
        .bind(app)
        .execute(&scene.world.pool)
        .await
        .unwrap();

    for person in [scene.owner.user_id, app] {
        let (status, answer) = scene.operator_delete(json!({"user_id": person})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["error"]["code"], "invalid");
    }
    for agent in [waiting, gone] {
        let (status, answer) = scene.operator_delete(json!({"user_id": agent})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
        assert_eq!(answer["error"]["code"], "agent_not_found");
    }
    let (status, answer) = scene
        .operator_delete(json!({"handle": "nobody_here"}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "user_not_found");
    let (status, _) = scene
        .operator_delete(json!({"user_id": gone, "handle": "x"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&scene.router, "POST", OPERATOR_DELETE, "", json!({})).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the public listener has no such route"
    );
    assert!(lines("auth.admin.agent_deleted", waiting).is_empty());
}

/// Holds the owner's row, starts `first` and `second` against it, and lets both go.
async fn race(scene: &Scene, first: (&str, String), second: (&str, String)) -> Vec<StatusCode> {
    let mut holder = scene.world.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
        .bind(scene.owner.user_id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let mut running = Vec::new();
    for (index, (who, path)) in [first, second].into_iter().enumerate() {
        let router = scene.router.clone();
        let token = if who == "admin" {
            scene.admin.access_token.clone()
        } else {
            scene.owner.access_token.clone()
        };
        running.push(tokio::spawn(async move {
            call(&router, "DELETE", &path, &token, json!({})).await.0
        }));
        wait_for_account_waiters(&scene.world.pool, index as i64 + 1).await;
    }
    holder.commit().await.unwrap();
    let mut statuses = Vec::new();
    for task in running {
        let done = tokio::time::timeout(Duration::from_secs(5), task).await;
        statuses.push(done.expect("no lock cycle").unwrap());
    }
    statuses.sort();
    statuses
}

#[tokio::test]
async fn two_deletes_at_once_delete_once_whoever_they_are() {
    for (first, second) in [("admin", "admin"), ("admin", "owner"), ("owner", "admin")] {
        let scene = scene().await;
        let agent = scene.enroll("atlas").await;
        let paths = |who: &str| match who {
            "admin" => format!("/v1/admin/agents/{}", agent.id()),
            _ => format!("/v1/agents/{}", agent.id()),
        };

        let statuses = race(&scene, (first, paths(first)), (second, paths(second))).await;

        assert_eq!(
            statuses,
            [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND],
            "{first} and {second}"
        );
        scene.assert_deleted(&agent).await;
    }
}

#[tokio::test]
async fn an_admin_who_lost_the_flag_while_waiting_deletes_nothing() {
    for how in ["flag cleared", "disabled"] {
        let scene = scene().await;
        let agent = scene.enroll("atlas").await;
        let mut holder = scene.world.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
            .bind(scene.owner.user_id)
            .execute(&mut *holder)
            .await
            .unwrap();
        let router = scene.router.clone();
        let path = format!("/v1/admin/agents/{}", agent.id());
        let token = scene.admin.access_token.clone();
        let running =
            tokio::spawn(async move { call(&router, "DELETE", &path, &token, json!({})).await.0 });
        wait_for_account_waiters(&scene.world.pool, 1).await;
        let admin = scene.admin.user_id;
        if how == "disabled" {
            scene.auth.disable_person(admin).await.unwrap();
        } else {
            scene.auth.set_admin_flag(admin, false).await.unwrap();
        }
        holder.commit().await.unwrap();

        let status = tokio::time::timeout(Duration::from_secs(5), running).await;
        assert_eq!(status.unwrap().unwrap(), StatusCode::NOT_FOUND, "{how}");
        let device = &agent.device;
        assert!(scene.auth.authenticate(&device.access_token).await.is_ok());
        assert_eq!(scene.outbox_count("user.deleted", agent.id()).await, 0);
    }
}
