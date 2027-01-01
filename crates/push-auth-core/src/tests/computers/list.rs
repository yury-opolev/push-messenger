//! What the agent of a session learns about the other sessions of its owner.

use std::sync::Arc;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::Value;

use super::super::agent_key::key_router;
use super::super::agents::call;
use super::life::{Desk, desk};
use super::*;
use crate::computers::places::{Places, RedisPlaces};

/// The sessions in this list are connected; `None`: nobody can tell.
#[derive(Debug)]
pub(super) struct Fixed(pub(super) Option<Vec<Uuid>>);

#[async_trait]
impl Places for Fixed {
    async fn taken(&self, agents: &[Uuid]) -> Option<Vec<bool>> {
        let connected = self.0.as_ref()?;
        Some(agents.iter().map(|id| connected.contains(id)).collect())
    }
}

/// A session agent and its access token.
pub(super) async fn session(desk: &Desk, sid: &str, name: &str) -> (Uuid, String) {
    let token = session_note(&desk.key, sid);
    let agent = desk.auth.open_session(&token, name).await.unwrap();
    let registration = &agent.registration.token;
    let tokens = desk
        .auth
        .register_device(registration, Uuid::now_v7(), "Session", "other")
        .await
        .unwrap();
    (agent.user_id, tokens.access_token)
}

async fn listed(auth: &Auth, token: &str) -> (StatusCode, Value) {
    let router = key_router(auth);
    call(&router, "GET", "/v1/computers/sessions", token, Value::Null).await
}

#[tokio::test]
async fn it_lists_the_other_open_sessions_of_the_owner() {
    let desk = desk().await;
    let (_, token) = session(&desk, "0123456789abcdef", "Mine").await;
    let (second, _) = session(&desk, "second-session-id", "Second").await;
    let (third, _) = session(&desk, "third-session-id-", "Third").await;
    let (archived, _) = session(&desk, "fourth-session-id", "Fourth").await;
    sqlx::query("UPDATE auth.session_agent SET archived_at = now() WHERE user_id = $1")
        .bind(archived)
        .execute(&desk.world.pool)
        .await
        .unwrap();
    let auth = desk
        .auth
        .clone()
        .with_places(Arc::new(Fixed(Some(vec![second]))));
    let (status, body) = listed(&auth, &token).await;
    assert_eq!(status, StatusCode::OK);
    // The handle too: no profile shows it before the two have a chat.
    let handle = async |id: Uuid| {
        let handle = "SELECT handle::text FROM auth.user_account WHERE user_id = $1";
        let handle = sqlx::query_scalar::<_, String>(handle).bind(id);
        handle.fetch_one(&desk.world.pool).await.unwrap()
    };
    let entry = |id: Uuid, handle: &str, name: &str, online: bool| {
        json!({"user_id": id, "handle": handle, "display_name": name,
            "computer_id": desk.computer, "computer_name": "Desk", "online": online})
    };
    let expected = [
        entry(second, &handle(second).await, "Second", true),
        entry(third, &handle(third).await, "Third", false),
    ];
    assert_eq!(body, json!({"sessions": expected}));

    // Without an answer about who is connected, the list says that it does not know.
    let auth = desk.auth.clone().with_places(Arc::new(Fixed(None)));
    let (_, body) = listed(&auth, &token).await;
    assert_eq!(body["sessions"][0]["online"], Value::Null);
}

#[tokio::test]
async fn nobody_else_has_the_list() {
    let desk = desk().await;
    let owner = desk.auth.tokens();
    let owner = owner
        .issue(desk.owner.user_id, desk.owner.device_id, unix_now())
        .0;
    let (status, _) = listed(&desk.auth, &owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = listed(&desk.auth, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A normal agent of `owner`, its handle and its access token.
pub(super) async fn agent_of(desk: &Desk, owner: Uuid) -> (Uuid, String, String) {
    let (agent, handle) = (
        Uuid::now_v7(),
        format!("a_{}", &owner.simple().to_string()[20..]),
    );
    let insert = "INSERT INTO auth.user_account \
                  (user_id, handle, display_name, kind, owner_user_id, email_verified_at) \
                  VALUES ($1, $2, 'Helper', 'agent', $3, now())";
    let insert = sqlx::query(insert).bind(agent).bind(&handle).bind(owner);
    insert.execute(&desk.world.pool).await.unwrap();
    let tokens = desk.auth.tokens();
    let device = Uuid::now_v7();
    let insert = "INSERT INTO auth.device (device_id, user_id, name, platform, registration_id) \
                  VALUES ($1, $2, 'Worker', 'other', $1)";
    let insert = sqlx::query(insert).bind(device).bind(agent);
    insert.execute(&desk.world.pool).await.unwrap();
    let token = tokens.issue(agent, device, unix_now()).0;
    (agent, handle, token)
}

/// For everybody else a session does not exist, as when they ask for contact with it.
#[tokio::test]
async fn only_the_owner_and_the_owners_agents_find_a_session_by_its_handle() {
    let desk = desk().await;
    let (session_id, session_token) = session(&desk, "0123456789abcdef", "Secret plan").await;
    let (_, sibling) = session(&desk, "second-session-id", "Second").await;
    let other = person(&desk.world, &desk.auth, "other").await;
    let (_, _, theirs) = agent_of(&desk, other.user_id).await;
    let (own_agent, own_handle, own) = agent_of(&desk, desk.owner.user_id).await;
    let token = |who: Caller| {
        let tokens = desk.auth.tokens();
        tokens.issue(who.user_id, who.device_id, unix_now()).0
    };
    let handle: String =
        sqlx::query_scalar("SELECT handle::text FROM auth.user_account WHERE user_id = $1")
            .bind(session_id)
            .fetch_one(&desk.world.pool)
            .await
            .unwrap();
    let router = key_router(&desk.auth);
    let find = async |handle: &str, token: &str| {
        let uri = format!("/v1/users/lookup?handle={handle}");
        call(&router, "GET", &uri, token, Value::Null).await
    };
    for viewer in [token(desk.owner), sibling, session_token, own] {
        let (status, body) = find(&handle, &viewer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["user_id"], json!(session_id));
    }
    let (_, unknown) = find("nobody_here", &theirs).await;
    for stranger in [token(other), theirs] {
        let (status, body) = find(&handle, &stranger).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, unknown, "nothing tells it from an unknown handle");
        // A normal agent is found as before.
        let (status, body) = find(&own_handle, &stranger).await;
        assert_eq!(
            (status, &body["user_id"]),
            (StatusCode::OK, &json!(own_agent))
        );
    }
}

#[tokio::test]
async fn a_place_in_redis_says_who_is_connected() {
    use testcontainers_modules::redis::Redis;
    use testcontainers_modules::testcontainers::ImageExt;
    use testcontainers_modules::testcontainers::runners::AsyncRunner;

    let container = Redis::default().with_tag("7-alpine").start().await.unwrap();
    let port = container.get_host_port_ipv4(6379).await.unwrap();
    let client = redis::Client::open(format!("redis://127.0.0.1:{port}")).unwrap();
    let mut redis = client.get_connection_manager().await.unwrap();
    let (here, away) = (Uuid::now_v7(), Uuid::now_v7());
    redis::cmd("HSET")
        .arg(push_proto::session_place_key(here))
        .arg(&["device", "d"])
        .exec_async(&mut redis)
        .await
        .unwrap();
    let places = RedisPlaces::new(redis);
    assert_eq!(places.taken(&[away, here]).await, Some(vec![false, true]));
    assert_eq!(places.taken(&[]).await, Some(Vec::new()));
    drop(container);
    assert_eq!(places.taken(&[here]).await, None);
}
