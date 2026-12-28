//! Browser sessions through the HTTP API (docs/browser-sessions.md): the cookie, its two
//! routes, how long it lasts and what never shows (Docker must be running).

use axum::body::Body;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use super::agents::{principal, setup, wait_for_account_waiters};
use super::{
    FakeIdentity, Offer, World, capture_logs, captured_logs, fake_token, password_user, routes,
    security_events, world_with,
};
use crate::AuthError;
use crate::browser_sessions::{BrowserSessions, SessionKind};
use crate::devices::{Caller, NewDevice};
use crate::entra::testing::unix_now;
use crate::invitations::InvitationRequest;
use crate::join_policy::JoinPolicy;

const SIGN_IN: &str = "/v1/auth/acme";
const RENEW: &str = "/v1/auth/session/renew";
const SESSION: &str = "/v1/auth/session";
const DELETED: &str = "__Host-push_session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0";
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const MARK: (&str, &str) = ("x-push-session", "1");

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

impl Answer {
    fn code(&self) -> &str {
        self.json["error"]["code"].as_str().unwrap_or_default()
    }

    fn set_cookie(&self) -> Option<&str> {
        assert!(self.headers.get_all(SET_COOKIE).iter().count() <= 1);
        let value = self.headers.get(SET_COOKIE)?;
        Some(value.to_str().unwrap())
    }

    /// The token in the cookie that this answer sets.
    fn token(&self) -> String {
        let cookie = self.set_cookie().expect("a cookie");
        let (pair, _) = cookie.split_once(';').unwrap();
        pair.strip_prefix("__Host-push_session=")
            .unwrap()
            .to_owned()
    }
}

/// A world that offers the provider `acme`, whose own sessions last two hours, and browser
/// sessions of these hours.
async fn world(idle_hours: u32, longest_hours: u32) -> World {
    let world = without_sessions().await;
    lasting(world, idle_hours, longest_hours)
}

async fn without_sessions() -> World {
    world_with(Offer::Both, Some(FakeIdentity::new("acme")), None).await
}

fn lasting(mut world: World, idle_hours: u32, longest_hours: u32) -> World {
    let sessions = BrowserSessions::new(idle_hours, longest_hours).unwrap();
    world.auth = world.auth.clone().with_browser_sessions(Some(sessions));
    world.router = routes(&world.auth);
    world
}

async fn send(
    world: &World,
    (method, uri): (&str, &str),
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
    let request = request.body(body).unwrap();
    let response = world.router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Answer {
        status: parts.status,
        headers: parts.headers,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn post(world: &World, uri: &str, body: Value) -> Answer {
    send(world, ("POST", uri), &[], Some(body)).await
}

fn person(name: &str) -> String {
    fake_token("https://id.acme.example", name, "", "")
}

async fn registration(world: &World, name: &str) -> String {
    let answer = post(world, SIGN_IN, json!({"token": person(name)})).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.json);
    let token = answer.json["registration_token"].as_str().unwrap();
    token.to_owned()
}

fn device(platform: &str, session: Option<&str>) -> Value {
    let mut body = json!({
        "name": "Browser", "platform": platform, "registration_id": Uuid::now_v7(),
    });
    if let Some(session) = session {
        body["session"] = json!(session);
    }
    body
}

async fn register(world: &World, registration: &str, body: Value) -> Answer {
    let bearer = format!("Bearer {registration}");
    let headers = [("authorization", bearer.as_str())];
    send(world, ("POST", "/v1/devices"), &headers, Some(body)).await
}

/// A browser of `name` with a cookie session.
async fn browser(world: &World, name: &str) -> Answer {
    let registration = registration(world, name).await;
    let answer = register(world, &registration, device("web", Some("cookie"))).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.json);
    answer
}

fn cookie(token: &str) -> String {
    format!("theme=dark; __Host-push_session={token}")
}

async fn renew(world: &World, token: &str, request_id: Option<Uuid>) -> Answer {
    let cookie = cookie(token);
    let headers = [MARK, ("cookie", cookie.as_str())];
    let body = json!({"request_id": request_id});
    send(world, ("POST", RENEW), &headers, Some(body)).await
}

async fn sign_out(world: &World, token: &str) -> Answer {
    let cookie = cookie(token);
    let headers = [MARK, ("cookie", cookie.as_str())];
    send(world, ("DELETE", SESSION), &headers, None).await
}

async fn is_signed_in(world: &World, answer: &Answer) -> bool {
    let bearer = format!("Bearer {}", answer.json["access_token"].as_str().unwrap());
    let headers = [("authorization", bearer.as_str())];
    let me = send(world, ("GET", "/v1/users/me"), &headers, None).await;
    me.status == StatusCode::OK
}

/// The end of the only device's session, in seconds from now.
async fn seconds_left(world: &World) -> i64 {
    let end: i64 = sqlx::query_scalar("SELECT session_expires_at FROM auth.device")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    end - unix_now()
}

/// Moves the sign-in of every cookie session into the past.
async fn signed_in_ago(world: &World, seconds: i64) {
    sqlx::query("UPDATE auth.device SET cookie_signed_in_at = cookie_signed_in_at - $1")
        .bind(seconds)
        .execute(&world.pool)
        .await
        .unwrap();
}

/// Lets `seconds` pass for every token and session, and cleans up old tokens as the worker
/// does.
async fn later(world: &World, seconds: i64) {
    for table in [
        "UPDATE auth.refresh_token SET rotated_at = rotated_at - make_interval(secs => $1), \
         expires_at = expires_at - make_interval(secs => $1)",
        "UPDATE auth.device SET session_expires_at = session_expires_at - $1::bigint, \
         cookie_signed_in_at = cookie_signed_in_at - $1::bigint",
    ] {
        sqlx::query(table)
            .bind(seconds as f64)
            .execute(&world.pool)
            .await
            .unwrap();
    }
    sqlx::query("SELECT auth.delete_expired_refresh_tokens(1000)")
        .execute(&world.pool)
        .await
        .unwrap();
}

fn is_about(seconds: i64, wanted: i64) -> bool {
    (wanted - 60..=wanted).contains(&seconds)
}

fn assert_dead(answer: &Answer, code: &str) {
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.code(), code);
    assert_eq!(answer.set_cookie(), Some(DELETED));
}

#[tokio::test]
async fn a_new_browser_gets_its_token_in_the_cookie_and_nowhere_else() {
    let world = world(720, 8760).await;
    let answer = browser(&world, "ann").await;
    let max_age = answer.json["refresh_expires_in_s"].as_i64().unwrap();
    assert!(is_about(max_age, 30 * DAY), "{max_age}");
    let token = answer.token();
    assert_eq!(token.len(), 43);
    assert_eq!(
        answer.set_cookie().unwrap(),
        format!(
            "__Host-push_session={token}; Path=/; Secure; HttpOnly; SameSite=Strict; \
             Max-Age={max_age}"
        )
    );
    assert_eq!(answer.headers["cache-control"], "no-store");
    assert!(!answer.json.to_string().contains(&token));
    let fields: Vec<&String> = answer.json.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "access_token",
            "device_id",
            "expires_in_s",
            "refresh_expires_in_s",
            "token_type",
            "user_id"
        ]
    );
    assert!(is_signed_in(&world, &answer).await);
}

#[tokio::test]
async fn a_known_browser_signs_in_again_with_or_without_the_cookie() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let mut body = json!({
        "token": person("ann"), "device_id": first.json["device_id"], "session": "cookie",
    });
    let again = post(&world, SIGN_IN, body.clone()).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.json);
    assert_eq!(again.json.get("refresh_token"), None);
    assert_ne!(again.token(), first.token());

    body.as_object_mut().unwrap().remove("session");
    let ordinary = post(&world, SIGN_IN, body).await;
    assert_eq!(ordinary.set_cookie(), None);
    let token = ordinary.json["refresh_token"].as_str().unwrap();
    // The provider's own two hours hold again.
    assert!(is_about(seconds_left(&world).await, 2 * HOUR));
    assert_dead(&renew(&world, &again.token(), None).await, "unauthorized");
    let refreshed = post(&world, "/v1/auth/refresh", json!({"refresh_token": token})).await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.json);
}

#[tokio::test]
async fn a_password_sign_in_can_ask_for_the_cookie_too() {
    let world = world(720, 8760).await;
    password_user(&world.auth, &world.pool, "pat", 0).await;
    let mut body = json!({"email": "pat@example.com", "password": "correct horse"});
    let signed_in = post(&world, "/v1/auth/login", body.clone()).await;
    let registration = signed_in.json["registration_token"].as_str().unwrap();
    let first = register(&world, registration, device("web", None)).await;
    assert!(first.json["refresh_token"].is_string());

    body["device_id"] = first.json["device_id"].clone();
    body["session"] = json!("cookie");
    let with_cookie = post(&world, "/v1/auth/login", body.clone()).await;
    assert_eq!(with_cookie.json.get("refresh_token"), None);
    let renewed = renew(&world, &with_cookie.token(), None).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.json);

    body.as_object_mut().unwrap().remove("session");
    let ordinary = post(&world, "/v1/auth/login", body).await;
    assert!(ordinary.json["refresh_token"].is_string());
    let end: Option<i64> = sqlx::query_scalar("SELECT session_expires_at FROM auth.device")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(end, None);
}

/// The rule is one of the account, so it holds for an app of Entra ID as well, whatever way
/// its sign-in comes.
#[tokio::test]
async fn an_app_of_entra_gets_no_cookie_session() {
    let (_world, auth, _, owner) = setup().await;
    let sessions = BrowserSessions::new(720, 8760).unwrap();
    let auth = auth.with_browser_sessions(Some(sessions));
    let caller = Caller {
        user_id: owner.user_id,
        device_id: owner.device_id,
    };
    let reserved = auth.reserve_agent(caller, "helper", "Helper").await;
    let app = principal(Uuid::new_v4());
    let code = reserved.unwrap().enrollment_code;
    let enrolled = auth.enroll_agent(&app, &code).await.unwrap();
    let mut device = NewDevice {
        registration_id: Uuid::now_v7(),
        name: "App",
        platform: "web",
        kind: SessionKind::Cookie,
    };
    let token = &enrolled.registration.token;
    let refused = auth.register(token, device).await;
    assert!(matches!(refused, Err(AuthError::Invalid(_))), "{refused:?}");
    device.kind = SessionKind::Ordinary;
    let known = auth.register(token, device).await.unwrap().device_id;
    let refused = auth
        .join_external_device_as(&app, Default::default(), known, SessionKind::Cookie)
        .await;
    assert!(matches!(refused, Err(AuthError::Invalid(_))), "{refused:?}");
}

#[tokio::test]
async fn a_sign_in_that_a_password_reset_overtakes_is_refused() {
    let world = world(720, 8760).await;
    let device = password_user(&world.auth, &world.pool, "pat", 1).await[0].device_id;
    let mut reset = world.pool.begin().await.unwrap();
    sqlx::query("UPDATE auth.user_account SET password_hash = 'new'")
        .execute(&mut *reset)
        .await
        .unwrap();
    let auth = world.auth.clone();
    let sign_in = tokio::spawn(async move {
        auth.login_device("pat@example.com", "correct horse", device)
            .await
    });
    wait_for_account_waiters(&world.pool, 1).await;
    reset.commit().await.unwrap();
    assert_eq!(
        sign_in.await.unwrap(),
        Err(AuthError::InvalidCredentials),
        "the old password was right only before the reset"
    );
}

/// Two sign-ins at once replace an outdated hash; the slower one must not be refused.
#[tokio::test]
async fn a_hash_that_another_sign_in_replaced_still_counts() {
    let world = world(720, 8760).await;
    let user = password_user(&world.auth, &world.pool, "pat", 1).await[0].user_id;
    let current: String = sqlx::query_scalar("SELECT password_hash FROM auth.user_account")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    let outdated = "a hash that is gone";
    let slower = world.auth.rehashed(user, "correct horse", outdated).await;
    assert_eq!(slower, Ok(current.clone()));
    let after_a_reset = world.auth.rehashed(user, "old password", outdated).await;
    assert_eq!(after_a_reset, Err(AuthError::InvalidCredentials));
    let replaced = world.auth.rehashed(user, "correct horse", &current).await;
    assert_ne!(replaced, Ok(current));
}

#[tokio::test]
async fn only_browsers_and_only_the_word_cookie_are_accepted() {
    let world = world(720, 8760).await;
    let registration = registration(&world, "ann").await;
    for body in [device("ios", Some("cookie")), device("web", Some("jar"))] {
        let refused = register(&world, &registration, body).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.code(), "invalid");
        assert_eq!(refused.set_cookie(), None);
    }
    let phone_body = device("ios", None);
    let phone = register(&world, &registration, phone_body.clone()).await;
    assert_eq!(phone.status, StatusCode::CREATED, "{}", phone.json);

    // The stored platform counts, not what a repeat of the registration says.
    let mut repeated = phone_body;
    repeated["platform"] = json!("web");
    repeated["session"] = json!("cookie");
    let refused = register(&world, &registration, repeated).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let known = json!({
        "token": person("ann"), "device_id": phone.json["device_id"], "session": "cookie",
    });
    let refused = post(&world, SIGN_IN, known).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let body = json!({"refresh_token": phone.json["refresh_token"]});
    let still = post(&world, "/v1/auth/refresh", body).await;
    assert_eq!(still.status, StatusCode::OK, "{}", still.json);
}

#[tokio::test]
async fn without_the_setting_nothing_is_used_up_and_there_are_no_routes() {
    let world = without_sessions().await.under(JoinPolicy::Invite);
    let invitation = world
        .auth
        .create_invitation(None, InvitationRequest::default())
        .await
        .unwrap();
    let mut body = json!({
        "token": person("ann"), "invitation_code": invitation.code, "session": "cookie",
    });
    let refused = post(&world, SIGN_IN, body.clone()).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.code(), "browser_sessions_disabled");
    assert_eq!(world.accounts().await, 0);

    body.as_object_mut().unwrap().remove("session");
    let joined = post(&world, SIGN_IN, body).await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.json);
    let registration = joined.json["registration_token"].as_str().unwrap();
    let refused = register(&world, registration, device("web", Some("cookie"))).await;
    assert_eq!(refused.code(), "browser_sessions_disabled");
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM auth.device")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(devices, 0);
    for route in [("POST", RENEW), ("DELETE", SESSION)] {
        let answer = send(&world, route, &[MARK], None).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{route:?}");
    }
}

#[tokio::test]
async fn a_renewal_changes_the_token_and_its_repeat_gives_the_same_one() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let id = Some(Uuid::now_v7());
    let renewed = renew(&world, &first.token(), id).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.json);
    assert_ne!(renewed.token(), first.token());
    assert_eq!(renewed.json.get("refresh_token"), None);
    assert_eq!(renewed.json["device_id"], first.json["device_id"]);
    let repeated = renew(&world, &first.token(), id).await;
    assert_eq!(repeated.token(), renewed.token());

    let next = renew(&world, &renewed.token(), None).await;
    assert_eq!(next.status, StatusCode::OK, "{}", next.json);
    // The first token was copied: everything of this device ends.
    assert_dead(&renew(&world, &first.token(), id).await, "unauthorized");
    assert_dead(&renew(&world, &next.token(), None).await, "unauthorized");
}

/// The page was closed before the new cookie came, and the person opens it days later.
#[tokio::test]
async fn a_lost_answer_can_be_asked_for_again_as_long_as_the_old_cookie_lives() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    later(&world, 5 * DAY).await;
    let id = Some(Uuid::now_v7());
    let lost = renew(&world, &first.token(), id).await;
    assert_eq!(lost.status, StatusCode::OK, "{}", lost.json);
    later(&world, 25 * HOUR).await;
    let after_a_day = renew(&world, &first.token(), id).await;
    assert_eq!(after_a_day.status, StatusCode::OK, "{}", after_a_day.json);
    assert_eq!(after_a_day.token(), lost.token());
    later(&world, 20 * DAY - 25 * HOUR).await;
    let after_weeks = renew(&world, &first.token(), id).await;
    assert_eq!(after_weeks.token(), lost.token());
    let max_age = after_weeks.json["refresh_expires_in_s"].as_i64().unwrap();
    assert!(is_about(max_age, 10 * DAY), "{max_age}");

    let next = renew(&world, &lost.token(), None).await;
    assert_eq!(next.status, StatusCode::OK, "{}", next.json);
    assert_dead(&renew(&world, &first.token(), id).await, "unauthorized");
    assert_dead(&renew(&world, &next.token(), None).await, "unauthorized");
}

#[tokio::test]
async fn a_lost_answer_ends_with_the_old_cookie_and_needs_its_request_id() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let id = Some(Uuid::now_v7());
    later(&world, 5 * DAY).await;
    renew(&world, &first.token(), id).await;
    later(&world, 26 * DAY).await;
    assert_dead(&renew(&world, &first.token(), id).await, "unauthorized");

    let second = browser(&world, "bob").await;
    let lost = renew(&world, &second.token(), id).await;
    later(&world, 25 * HOUR).await;
    let other = renew(&world, &second.token(), Some(Uuid::now_v7())).await;
    assert_dead(&other, "unauthorized");
    assert_dead(&renew(&world, &lost.token(), None).await, "unauthorized");
}

#[tokio::test]
async fn an_ordinary_device_still_has_a_day_to_ask_again() {
    let world = world(720, 8760).await;
    let first = password_user(&world.auth, &world.pool, "pat", 1).await;
    let id = Some(Uuid::now_v7());
    let token = &first[0].refresh_token;
    let lost = world.auth.renew(token, id).await.unwrap();
    let again = world.auth.renew(token, id).await.unwrap();
    assert_eq!(again.refresh_token, lost.refresh_token);
    later(&world, 25 * HOUR).await;
    assert_eq!(
        world.auth.renew(token, id).await,
        Err(AuthError::Unauthorized)
    );
}

#[tokio::test]
async fn signing_out_with_an_old_cookie_removes_only_its_device() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let other = browser(&world, "ann").await;
    later(&world, 5 * DAY).await;
    renew(&world, &first.token(), Some(Uuid::now_v7())).await;
    renew(&world, &other.token(), None).await;
    later(&world, 20 * DAY).await;
    let signed_out = sign_out(&world, &first.token()).await;
    assert_eq!(signed_out.status, StatusCode::NO_CONTENT);
    let left: Vec<Uuid> =
        sqlx::query_scalar("SELECT device_id FROM auth.device WHERE revoked_at IS NULL")
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(json!(left), json!([other.json["device_id"]]));
}

#[tokio::test]
async fn without_exactly_one_cookie_there_is_no_session() {
    let world = world(720, 8760).await;
    let token = browser(&world, "ann").await.token();
    let twice = format!("{}; {}", cookie(&token), cookie(&token));
    for headers in [&[MARK][..], &[MARK, ("cookie", twice.as_str())]] {
        let answer = send(&world, ("POST", RENEW), headers, Some(json!({}))).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert_eq!(answer.code(), "no_session");
        assert_eq!(answer.headers["www-authenticate"], "Bearer");
        assert_eq!(answer.set_cookie(), None);
    }
    assert_dead(&renew(&world, "unknown", None).await, "unauthorized");
    assert_eq!(renew(&world, &token, None).await.status, StatusCode::OK);
}

#[tokio::test]
async fn another_site_changes_nothing() {
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let cookie = cookie(&first.token());
    let cookie = ("cookie", cookie.as_str());
    for headers in [
        &[cookie][..],
        &[cookie, ("x-push-session", "0")],
        &[cookie, MARK, ("sec-fetch-site", "cross-site")],
        &[cookie, MARK, ("sec-fetch-site", "same-site")],
        &[cookie, MARK, ("sec-fetch-site", "none")],
        &[cookie, ("sec-fetch-site", "same-origin")],
    ] {
        for route in [("POST", RENEW), ("DELETE", SESSION)] {
            let answer = send(&world, route, headers, Some(json!({}))).await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{route:?}");
            assert_eq!(answer.code(), "forbidden_origin");
            assert_eq!(answer.set_cookie(), None);
        }
    }
    // Without a body too: the header is looked at first.
    let bare = send(&world, ("POST", RENEW), &[cookie], None).await;
    assert_eq!(bare.status, StatusCode::FORBIDDEN);
    let own = [cookie, MARK, ("sec-fetch-site", "same-origin")];
    let answer = send(&world, ("POST", RENEW), &own, Some(json!({}))).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.json);
}

#[tokio::test]
async fn a_failure_of_the_server_keeps_the_cookie() {
    let world = world(720, 8760).await;
    let token = browser(&world, "ann").await.token();
    world.pool.close().await;
    for answer in [
        renew(&world, &token, None).await,
        sign_out(&world, &token).await,
    ] {
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer.set_cookie(), None);
    }
}

#[tokio::test]
async fn each_renewal_moves_the_end_up_to_the_longest_time() {
    let world = world(48, 72).await;
    let first = browser(&world, "ann").await;
    assert!(is_about(seconds_left(&world).await, 2 * DAY));
    signed_in_ago(&world, DAY - HOUR).await;
    let second = renew(&world, &first.token(), None).await;
    let max_age = second.json["refresh_expires_in_s"].as_i64().unwrap();
    assert!(is_about(max_age, 2 * DAY), "{max_age}");
    signed_in_ago(&world, DAY).await;
    let id = Some(Uuid::now_v7());
    let third = renew(&world, &second.token(), id).await;
    let max_age = third.json["refresh_expires_in_s"].as_i64().unwrap();
    assert!(is_about(max_age, DAY + HOUR), "{max_age}");
    assert!(is_about(seconds_left(&world).await, DAY + HOUR));

    // A new sign-in starts the longest time again.
    let body = json!({
        "token": person("ann"), "device_id": first.json["device_id"], "session": "cookie",
    });
    let again = post(&world, SIGN_IN, body).await;
    let max_age = again.json["refresh_expires_in_s"].as_i64().unwrap();
    assert!(is_about(max_age, 2 * DAY), "{max_age}");
}

#[tokio::test]
async fn a_session_ends_when_it_is_idle_or_too_old() {
    let world = world(48, 72).await;
    let idle = browser(&world, "ann").await;
    sqlx::query("UPDATE auth.device SET session_expires_at = $1")
        .bind(unix_now() - 1)
        .execute(&world.pool)
        .await
        .unwrap();
    let ended = renew(&world, &idle.token(), None).await;
    assert_dead(&ended, "session_expired");

    // A shorter longest time also counts for a session that began before.
    let old = browser(&world, "bob").await;
    signed_in_ago(&world, 11 * HOUR).await;
    let world = lasting(world, 10, 10);
    assert_dead(&renew(&world, &old.token(), None).await, "session_expired");
}

#[tokio::test]
async fn an_idle_time_of_more_than_30_days_holds() {
    let world = world(1000, 8760).await;
    let first = browser(&world, "ann").await;
    let renewed = renew(&world, &first.token(), None).await;
    for answer in [&first, &renewed] {
        let max_age = answer.json["refresh_expires_in_s"].as_i64().unwrap();
        assert!(is_about(max_age, 1000 * HOUR), "{max_age}");
    }
    let stored: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM max(expires_at) - now())::float8 FROM auth.refresh_token",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(is_about(stored.ceil() as i64, 1000 * HOUR), "{stored}");
}

#[tokio::test]
async fn the_two_kinds_of_token_do_not_mix() {
    let world = world(720, 8760).await;
    let with_cookie = browser(&world, "ann").await;
    let registration = registration(&world, "bob").await;
    let ordinary = register(&world, &registration, device("web", None)).await;
    let json_token = ordinary.json["refresh_token"].as_str().unwrap();
    assert_eq!(ordinary.set_cookie(), None);

    let body = json!({"refresh_token": with_cookie.token()});
    let refused = post(&world, "/v1/auth/refresh", body).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    assert_eq!(refused.set_cookie(), None);
    assert_dead(&renew(&world, json_token, None).await, "unauthorized");
    let signed_out = sign_out(&world, json_token).await;
    assert_eq!(signed_out.status, StatusCode::NO_CONTENT);
    assert!(is_signed_in(&world, &ordinary).await);

    // Both still work in their own way: nothing was revoked.
    let renewed = renew(&world, &with_cookie.token(), None).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.json);
    let body = json!({"refresh_token": json_token});
    let refreshed = post(&world, "/v1/auth/refresh", body).await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.json);
}

#[tokio::test]
async fn signing_out_revokes_the_device_and_always_takes_the_cookie() {
    capture_logs();
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    // The answer to this renewal was lost; the browser still has the first token.
    renew(&world, &first.token(), None).await;
    let signed_out = sign_out(&world, &first.token()).await;
    assert_eq!(signed_out.status, StatusCode::NO_CONTENT);
    assert_eq!(signed_out.set_cookie(), Some(DELETED));
    assert!(!is_signed_in(&world, &first).await);
    let revoked = |outbox: Vec<(String, Value)>| {
        let is_revoked = |(kind, _): &(String, Value)| kind == "device.revoked";
        outbox.into_iter().filter(is_revoked).count()
    };
    assert_eq!(revoked(world.outbox().await), 1);

    let without = send(&world, ("DELETE", SESSION), &[MARK], None).await;
    for answer in [
        without,
        sign_out(&world, &first.token()).await,
        sign_out(&world, "unknown").await,
    ] {
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
        assert_eq!(answer.set_cookie(), Some(DELETED));
    }
    assert_eq!(revoked(world.outbox().await), 1);
    let events: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["route"] == SESSION)
        .filter(|event| {
            event["device_id"].is_null() || event["device_id"] == first.json["device_id"]
        })
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["event"], "auth.device.revoked");
}

#[tokio::test]
async fn a_disabled_person_and_a_removed_device_lose_the_cookie() {
    let world = world(720, 8760).await;
    let ann = browser(&world, "ann").await;
    let user: Uuid = serde_json::from_value(ann.json["user_id"].clone()).unwrap();
    sqlx::query("UPDATE auth.user_account SET disabled_at = now() WHERE user_id = $1")
        .bind(user)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_dead(&renew(&world, &ann.token(), None).await, "unauthorized");

    let bob = browser(&world, "bob").await;
    let bearer = format!("Bearer {}", bob.json["access_token"].as_str().unwrap());
    let path = format!("/v1/devices/{}", bob.json["device_id"].as_str().unwrap());
    let headers = [("authorization", bearer.as_str())];
    let removed = send(&world, ("DELETE", &path), &headers, None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert_dead(&renew(&world, &bob.token(), None).await, "unauthorized");
}

#[tokio::test]
async fn no_token_is_in_the_log_or_in_an_error() {
    capture_logs();
    let world = world(720, 8760).await;
    let first = browser(&world, "ann").await;
    let id = Some(Uuid::now_v7());
    let second = renew(&world, &first.token(), id).await;
    renew(&world, &first.token(), id).await;
    let third = renew(&world, &second.token(), None).await;
    let reused = renew(&world, &first.token(), None).await;
    assert_dead(&reused, "unauthorized");
    sign_out(&world, &third.token()).await;
    let logs = captured_logs();
    assert!(logs.contains(RENEW), "the refusal is logged");
    for token in [first.token(), second.token(), third.token()] {
        assert!(!logs.contains(&token));
        assert!(!reused.json.to_string().contains(&token));
    }
}
