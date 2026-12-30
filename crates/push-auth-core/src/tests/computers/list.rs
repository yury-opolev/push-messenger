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
struct Fixed(Option<Vec<Uuid>>);

#[async_trait]
impl Places for Fixed {
    async fn taken(&self, agents: &[Uuid]) -> Option<Vec<bool>> {
        let connected = self.0.as_ref()?;
        Some(agents.iter().map(|id| connected.contains(id)).collect())
    }
}

/// A session agent and its access token.
async fn session(desk: &Desk, sid: &str, name: &str) -> (Uuid, String) {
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
    let entry = |id: Uuid, name: &str, online: bool| {
        json!({"user_id": id, "display_name": name, "computer_id": desk.computer,
            "computer_name": "Desk", "online": online})
    };
    let expected = [entry(second, "Second", true), entry(third, "Third", false)];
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
