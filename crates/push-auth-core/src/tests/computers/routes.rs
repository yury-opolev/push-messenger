//! The HTTP routes of computers.

use axum::Router;
use axum::http::StatusCode;
use serde_json::Value;

use super::super::agent_key::key_router;
use super::super::agents::call;
use super::*;

struct Http {
    world: World,
    auth: Auth,
    router: Router,
    token: String,
    key: TestKey,
}

async fn http() -> Http {
    let (world, auth) = computer_world().await;
    let token = password_user(&auth, &world.pool, "owner", 1)
        .await
        .remove(0)
        .access_token;
    let router = key_router(&auth);
    Http {
        world,
        auth,
        router,
        token,
        key: TestKey::generate(),
    }
}

impl Http {
    async fn send(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        call(&self.router, method, path, &self.token, body).await
    }

    fn grant_body(&self) -> Value {
        json!({"name": "Desk", "key_thumbprint": self.key.thumbprint(),
            "challenge": challenge(VERIFIER)})
    }

    /// Connects the key as the browser way does, and returns the computer's id.
    async fn connected(&self) -> String {
        let (status, granted) = self
            .send("POST", "/v1/computers/grants", self.grant_body())
            .await;
        assert_eq!(status, StatusCode::CREATED, "{granted}");
        assert_eq!(granted["expires_in_s"], 120);
        let body = json!({"token": note(&self.key, "connect"), "code": granted["code"],
            "verifier": VERIFIER});
        let (status, answer) = call(&self.router, "POST", "/v1/computers", "", body).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        answer["computer_id"].as_str().unwrap().to_owned()
    }
}

fn assert_refused((status, body): (StatusCode, Value), expected: u16, code: &str) {
    assert_eq!(
        (status.as_u16(), &body["error"]["code"]),
        (expected, &json!(code)),
        "{body}"
    );
}

#[tokio::test]
async fn a_program_learns_the_audience_and_the_web_app_without_a_sign_in() {
    let http = http().await;
    let (status, body) = call(&http.router, "GET", "/v1/computers/config", "", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"audience": AUDIENCE, "web_url": null, "typed_codes": true})
    );

    let settings = ComputerSettings {
        web_url: Some("https://chat.example.com".to_owned()),
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    let router = key_router(&http.auth.clone().with_computers(Some(settings)));
    let (_, body) = call(&router, "GET", "/v1/computers/config", "", Value::Null).await;
    assert_eq!(body["web_url"], "https://chat.example.com");
}

#[tokio::test]
async fn the_browser_way_connects_lists_renames_and_disconnects() {
    let http = http().await;
    let id = http.connected().await;
    let (status, body) = http.send("GET", "/v1/computers", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let listed = &body["computers"][0];
    assert_eq!(listed["computer_id"], id);
    assert_eq!(listed["name"], "Desk");
    assert_eq!(listed["key_thumbprint"], http.key.thumbprint());
    assert_eq!(listed["state"], "connected");
    assert_eq!(listed["sessions"], 0);
    assert!(listed["connected_at"].is_string() && listed["last_used_at"].is_string());

    let path = format!("/v1/computers/{id}");
    let (status, _) = http.send("PATCH", &path, json!({"name": "Attic"})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
    assert_eq!(body["computers"][0]["name"], "Attic");

    let (status, _) = http.send("DELETE", &path, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
    assert_eq!(body, json!({"computers": []}));
    assert_refused(
        http.send("DELETE", &path, Value::Null).await,
        404,
        "not_found",
    );
    assert_refused(
        http.send("DELETE", "/v1/computers/x", Value::Null).await,
        404,
        "not_found",
    );
}

#[tokio::test]
async fn a_typed_code_connects_after_the_approval_and_the_computer_can_leave() {
    let http = http().await;
    let (status, made) = http.send("POST", "/v1/computers/codes", json!({})).await;
    assert_eq!(
        (status, &made["expires_in_s"]),
        (StatusCode::CREATED, &json!(600))
    );
    let body = json!({"token": note(&http.key, "connect"), "enrollment_code": made["code"],
        "name": "Server room"});
    // No success: an older program would take one for a connection.
    let used = call(&http.router, "POST", "/v1/computers", "", body).await;
    assert_refused(used, 403, "approval_needed");
    let state = async || {
        let body = json!({"token": note(&http.key, "status")});
        let path = "/v1/computers/status";
        let (status, state) = call(&http.router, "POST", path, "", body).await;
        assert_eq!(status, StatusCode::OK);
        state
    };
    assert_eq!(state().await, json!({"state": "waiting"}));

    let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
    let listed = &body["computers"][0];
    let thumbprint = http.key.thumbprint();
    assert_eq!(listed["state"], "approval_needed");
    assert_eq!(listed["key_thumbprint"], thumbprint);
    assert_eq!(listed["approval"]["name"], "Server room");
    assert!(listed["approval"]["expires_at"].is_string());
    let id = listed["computer_id"].as_str().unwrap();
    let path = format!("/v1/computers/{id}/approve");
    let agent = agent_token(&http).await;
    let seen = json!({"key_thumbprint": thumbprint});
    let as_agent = call(&http.router, "POST", &path, &agent, seen.clone()).await;
    assert_refused(as_agent, 404, "not_found");
    let other = json!({"key_thumbprint": TestKey::generate().thumbprint()});
    assert_refused(http.send("POST", &path, other).await, 404, "not_found");
    let (status, _) = http.send("POST", &path, seen.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_refused(http.send("POST", &path, seen).await, 404, "not_found");
    assert_eq!(
        state().await,
        json!({"state": "connected", "computer_id": id})
    );

    let leave = || json!({"token": note(&http.key, "disconnect")});
    let path = "/v1/computers/disconnect";
    let (status, _) = call(&http.router, "POST", path, "", leave()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let again = call(&http.router, "POST", path, "", leave()).await;
    assert_refused(again, 403, "computer_disconnected");
}

#[tokio::test]
async fn without_typed_codes_only_the_browser_connects() {
    let mut http = http().await;
    let (_, made) = http.send("POST", "/v1/computers/codes", json!({})).await;
    let settings = ComputerSettings {
        web_url: Some("https://chat.example.com".to_owned()),
        typed_codes: false,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    http.router = key_router(&http.auth.clone().with_computers(Some(settings)));

    let (_, config) = call(&http.router, "GET", "/v1/computers/config", "", Value::Null).await;
    assert_eq!(config["typed_codes"], false);
    let refused = http.send("POST", "/v1/computers/codes", json!({})).await;
    assert_refused(refused, 404, "not_found");
    // A code from before the change.
    let body = json!({"token": note(&http.key, "connect"), "enrollment_code": made["code"],
        "name": "Desk"});
    let refused = call(&http.router, "POST", "/v1/computers", "", body).await;
    assert_refused(refused, 400, "enrollment_invalid");
    http.connected().await;
}

#[tokio::test]
async fn a_new_computer_is_marked_until_its_owner_has_seen_it() {
    let http = http().await;
    let id = http.connected().await;
    let listed = async || {
        let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
        let computer = &body["computers"][0];
        (computer["is_new"].clone(), computer["connected_by"].clone())
    };
    assert_eq!(listed().await, (json!(true), json!("browser")));

    let path = format!("/v1/computers/{id}/seen");
    let agent = agent_token(&http).await;
    let as_agent = call(&http.router, "POST", &path, &agent, json!({})).await;
    assert_refused(as_agent, 404, "not_found");
    assert_eq!(listed().await.0, true);
    for _ in 0..2 {
        let (status, _) = http.send("POST", &path, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(listed().await.0, false);
    }
    // The same computer once more is no news; after it was gone, it is.
    http.connected().await;
    assert_eq!(listed().await.0, false);
    http.send("DELETE", &format!("/v1/computers/{id}"), Value::Null)
        .await;
    let gone = http.send("POST", &path, json!({})).await;
    assert_refused(gone, 404, "not_found");
    assert_eq!(http.connected().await, id);
    assert_eq!(listed().await.0, true);
}

#[tokio::test]
async fn a_new_computer_cannot_hide_by_leaving() {
    let http = http().await;
    let id = http.connected().await;
    let leave = json!({"token": note(&http.key, "disconnect")});
    let (status, _) = call(&http.router, "POST", "/v1/computers/disconnect", "", leave).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
    let listed = &body["computers"][0];
    assert_eq!(listed["computer_id"], id);
    assert_eq!(
        (&listed["is_new"], &listed["state"]),
        (&json!(true), &json!("disconnected"))
    );

    let path = format!("/v1/computers/{id}/seen");
    let (status, _) = http.send("POST", &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = http.send("GET", "/v1/computers", Value::Null).await;
    assert_eq!(body, json!({"computers": []}));
}

#[tokio::test]
async fn a_connect_body_names_one_way_and_all_of_it() {
    let http = http().await;
    for body in [
        json!({}),
        json!({"code": "a", "verifier": "b"}),
        json!({"token": "t"}),
        json!({"token": "t", "code": "a"}),
        json!({"token": "t", "enrollment_code": "a"}),
        json!({"token": "t", "code": "a", "verifier": "b", "enrollment_code": "c", "name": "d"}),
    ] {
        let answer = call(&http.router, "POST", "/v1/computers", "", body).await;
        assert_refused(answer, 400, "invalid");
    }
}

#[tokio::test]
async fn the_owner_routes_need_a_person() {
    let http = http().await;
    let id = http.connected().await;
    let agent = agent_token(&http).await;
    let path = format!("/v1/computers/{id}");
    for (method, path, body) in [
        ("GET", "/v1/computers", Value::Null),
        ("POST", "/v1/computers/grants", http.grant_body()),
        ("POST", "/v1/computers/codes", json!({})),
        ("PATCH", path.as_str(), json!({"name": "Attic"})),
        ("DELETE", path.as_str(), Value::Null),
    ] {
        let as_agent = call(&http.router, method, path, &agent, body.clone()).await;
        assert_refused(as_agent, 404, "not_found");
        let as_nobody = call(&http.router, method, path, "", body).await;
        assert_refused(as_nobody, 401, "unauthorized");
    }
}

#[tokio::test]
async fn a_computer_opens_a_session_and_its_token_registers_a_device() {
    let http = http().await;
    http.connected().await;
    let sid = "0123456789abcdef";
    let open =
        |sid: &str| json!({"token": session_note(&http.key, sid), "display_name": "Fix the build"});
    let path = "/v1/computers/sessions";
    let (status, first) = call(&http.router, "POST", path, "", open(sid)).await;
    assert_eq!(
        (status, &first["created"]),
        (StatusCode::CREATED, &json!(true))
    );
    let (status, again) = call(&http.router, "POST", path, "", open(sid)).await;
    assert_eq!((status, &again["created"]), (StatusCode::OK, &json!(false)));
    assert_eq!(first["user_id"], again["user_id"]);

    let token = again["registration_token"].as_str().unwrap();
    let device = json!({"name": "Session", "platform": "other", "registration_id": Uuid::now_v7()});
    let (status, tokens) = call(&http.router, "POST", "/v1/devices", token, device).await;
    assert_eq!(status, StatusCode::CREATED, "{tokens}");
    assert_eq!(tokens["user_id"], first["user_id"]);

    let agent = tokens["access_token"].as_str().unwrap();
    let as_agent = call(&http.router, "GET", "/v1/computers", agent, Value::Null).await;
    assert_refused(as_agent, 404, "not_found");
    let stranger = json!({"token": session_note(&TestKey::generate(), sid), "display_name": "X"});
    let refused = call(&http.router, "POST", path, "", stranger).await;
    assert_refused(refused, 403, "not_connected");
}

/// The access token of an agent that the person owns.
async fn agent_token(http: &Http) -> String {
    let mine = http.auth.authenticate(&http.token).await.unwrap();
    let agent = Uuid::now_v7();
    let device = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id, \
         email_verified_at) VALUES ($1, 'helper', 'Helper', 'agent', $2, now())",
    )
    .bind(agent)
    .bind(mine.user_id)
    .execute(&http.world.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auth.device (device_id, user_id, name, platform, registration_id) \
         VALUES ($1, $2, 'Box', 'desktop', $1)",
    )
    .bind(device)
    .bind(agent)
    .execute(&http.world.pool)
    .await
    .unwrap();
    http.auth.tokens().issue(agent, device, unix_now()).0
}

#[tokio::test]
async fn without_computers_there_are_no_routes() {
    let http = http().await;
    let router = key_router(&http.auth.clone().with_computers(None));
    for (method, path) in [
        ("GET", "/v1/computers/config"),
        ("GET", "/v1/computers"),
        ("POST", "/v1/computers"),
        ("POST", "/v1/computers/grants"),
        ("POST", "/v1/computers/codes"),
        ("POST", "/v1/computers/disconnect"),
        ("POST", "/v1/computers/sessions"),
    ] {
        let answer = call(&router, method, path, &http.token, json!({})).await;
        assert_refused(answer, 404, "not_found");
    }
}
